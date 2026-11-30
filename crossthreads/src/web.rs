//! Browser backend. Without `+atomics` everything runs on the current thread. With it, a
//! pool of Web Workers instantiates this same module on the shared memory and runs one
//! shared `Executor`, each on its own JS event loop (so promises and timers keep working).
//! Both builds can run serde-typed jobs on isolates (separate instances, so parallel even
//! without SharedArrayBuffer).

use crate::{JoinHandle, task};
use futures_channel::oneshot;
use std::{future::Future, time::Duration};
use wasm_bindgen::{JsValue, closure::Closure, prelude::wasm_bindgen};

#[wasm_bindgen]
extern "C" {
	// The global `setTimeout`, available on both `Window` and `WorkerGlobalScope`.
	#[wasm_bindgen(js_name = setTimeout)]
	fn set_timeout(handler: &JsValue, ms: i32) -> JsValue;
}

/// Runs `future` on the current thread's JS event loop. It does not need to be `Send`.
pub fn spawn_local<F>(future: F) -> JoinHandle<F::Output>
where
	F: Future + 'static,
	F::Output: 'static,
{
	let (task, handle) = task(future);
	wasm_bindgen_futures::spawn_local(task);
	handle
}

/// Runs your async entry point on the page's event loop and returns immediately.
pub fn run<F: Future<Output = ()> + 'static>(future: F) {
	wasm_bindgen_futures::spawn_local(future);
}

/// Does nothing in the browser (the event loop already runs local tasks); returns `false`.
pub fn tick() -> bool {
	false
}

/// Whether this thread is an isolate worker. Use it to skip app start-up code
/// (`#[wasm_bindgen(start)]` also runs when an isolate instantiates the module).
pub fn is_isolate() -> bool {
	js_sys::Reflect::get(&js_sys::global(), &"crossthreadsIsolate".into()).is_ok_and(|v| v.is_truthy())
}

/// Completes after `duration`, counted from this call. Uses the calling thread's
/// `setTimeout`, so it can't fire while that thread is blocked in `block_on`.
pub fn sleep(duration: Duration) -> impl Future<Output = ()> + Send + 'static {
	let (tx, rx) = oneshot::channel();
	let ms = duration.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
	// JS owns the closure and frees it after the single call.
	set_timeout(&Closure::once_into_js(move || {
		let _ = tx.send(());
	}), ms);
	async move {
		let _ = rx.await;
	}
}

#[cfg(not(target_feature = "atomics"))]
pub use single::*;

#[cfg(not(target_feature = "atomics"))]
mod single {
	use super::*;

	/// Runs `future` concurrently. Without threads it shares the current thread.
	pub fn spawn_async<F>(future: F) -> JoinHandle<F::Output>
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		spawn_local(future)
	}

	pub fn available_parallelism() -> usize {
		1
	}

	pub fn is_threaded() -> bool {
		false
	}
}

#[cfg(target_feature = "atomics")]
pub use threads::*;

#[cfg(target_feature = "atomics")]
mod threads {
	//! The main thread may never block, and std's mutexes block when contended, so nothing
	//! here (or in the locks and channels the main thread uses) may take a std mutex. The
	//! pool is a lock-free queue of `async_task` runnables; the only lock is the spinning
	//! critical section below, also used by event-listener (async-lock, async-channel).

	use super::*;
	use async_task::Runnable;
	use concurrent_queue::ConcurrentQueue;
	use critical_section::Mutex as CsMutex;
	use std::{
		cell::{Cell, RefCell},
		future::poll_fn,
		hint,
		sync::{
			Once,
			atomic::{AtomicBool, Ordering},
		},
		task::{Poll, Waker},
	};
	use wasm_bindgen_futures::JsFuture;

	#[wasm_bindgen(module = "/src/worker.js")]
	extern "C" {
		#[wasm_bindgen(js_name = startWorker)]
		fn start_worker(module: &JsValue, memory: &JsValue, glue_url: &str);
		#[wasm_bindgen(js_name = glueUrl)]
		fn glue_url() -> String;
		#[wasm_bindgen(js_name = macrotask)]
		fn macrotask() -> js_sys::Promise;
		#[wasm_bindgen(js_name = hardwareConcurrency)]
		fn hardware_concurrency() -> u32;
	}

	/// Tasks ready to run on any worker.
	static QUEUE: ConcurrentQueue<Runnable> = ConcurrentQueue::unbounded();
	/// Idle workers, woken one per scheduled task.
	static SLEEPERS: CsMutex<RefCell<Vec<Waker>>> = CsMutex::new(RefCell::new(Vec::new()));

	thread_local! {
		static IS_WORKER: Cell<bool> = const { Cell::new(false) };
	}

	fn schedule(runnable: Runnable) {
		QUEUE.push(runnable).expect("the task queue is never closed");
		let sleeper = critical_section::with(|cs| SLEEPERS.borrow_ref_mut(cs).pop());
		if let Some(sleeper) = sleeper {
			sleeper.wake();
		}
	}

	/// Waits until the queue has work, registered as a sleeper so `schedule` can wake us.
	async fn wait_for_work() {
		poll_fn(|cx| {
			if !QUEUE.is_empty() {
				return Poll::Ready(());
			}
			critical_section::with(|cs| {
				let mut sleepers = SLEEPERS.borrow_ref_mut(cs);
				if !sleepers.iter().any(|w| w.will_wake(cx.waker())) {
					sleepers.push(cx.waker().clone());
				}
			});
			// A push between the first check and registering would otherwise be missed.
			if QUEUE.is_empty() { Poll::Pending } else { Poll::Ready(()) }
		})
		.await
	}

	/// A re-entrant spin lock as the program's critical section. Spinning (instead of
	/// `Atomics.wait`) is what makes it safe on the main thread.
	struct SpinCriticalSection;
	critical_section::set_impl!(SpinCriticalSection);

	static CS_LOCKED: AtomicBool = AtomicBool::new(false);
	thread_local! {
		static CS_DEPTH: Cell<u32> = const { Cell::new(0) };
	}

	unsafe impl critical_section::Impl for SpinCriticalSection {
		unsafe fn acquire() -> critical_section::RawRestoreState {
			CS_DEPTH.with(|depth| {
				if depth.get() == 0 {
					while CS_LOCKED.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
						hint::spin_loop();
					}
				}
				depth.set(depth.get() + 1);
			});
			Default::default()
		}

		unsafe fn release(_: critical_section::RawRestoreState) {
			CS_DEPTH.with(|depth| {
				depth.set(depth.get() - 1);
				if depth.get() == 0 {
					CS_LOCKED.store(false, Ordering::Release);
				}
			});
		}
	}

	/// Runs `future` on the worker pool, starting the workers on first use.
	pub fn spawn_async<F>(future: F) -> JoinHandle<F::Output>
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		static START: Once = Once::new();
		START.call_once(|| {
			let glue = glue_url();
			for _ in 0..available_parallelism() {
				start_worker(&wasm_bindgen::module(), &wasm_bindgen::memory(), &glue);
			}
		});
		let (task, handle) = task(future);
		let (runnable, task) = async_task::spawn(task, schedule);
		runnable.schedule();
		task.detach();
		handle
	}

	/// Called by `worker.js` once a worker has instantiated the module.
	#[doc(hidden)]
	#[wasm_bindgen]
	pub fn __crossthreads_worker() {
		IS_WORKER.set(true);
		wasm_bindgen_futures::spawn_local(async {
			loop {
				for _ in 0..64 {
					match QUEUE.pop() {
						Ok(runnable) => drop(runnable.run()),
						Err(_) => wait_for_work().await,
					}
				}
				// Let this worker's timers, promise callbacks and messages run.
				let _ = JsFuture::from(macrotask()).await;
			}
		});
	}

	/// Blocks the current worker (and its JS event loop) until `future` completes.
	pub fn block_on<F: Future>(future: F) -> F::Output {
		assert!(
			IS_WORKER.get(),
			"crossthreads::block_on can't block the browser's main thread; await the future instead"
		);
		futures_lite::future::block_on(future)
	}

	/// `navigator.hardwareConcurrency`: the number of pool workers.
	pub fn available_parallelism() -> usize {
		(hardware_concurrency() as usize).max(1)
	}

	pub fn is_threaded() -> bool {
		true
	}
}

#[cfg(feature = "isolate")]
pub use isolate::*;

/// Isolates (both browser builds): workers with their own instance of this module and their
/// own memory, exchanging bytes, so a crash stays inside its isolate. A plain `fn` pointer
/// is a function-table index, which is the same in every instance of the module, so a job
/// is sent as two indices (a typed trampoline and `f`) plus the serialized input.
#[cfg(feature = "isolate")]
mod isolate {
	use super::*;
	use crate::IsolateError;
	use serde::{Serialize, de::DeserializeOwned};
	use std::sync::OnceLock;
	use wasm_bindgen::JsCast;
	use wasm_bindgen_futures::JsFuture;

	#[wasm_bindgen(module = "/src/worker.js")]
	extern "C" {
		#[wasm_bindgen(js_name = isolateRun)]
		fn isolate_run(module: &JsValue, glue_url: &str, trampoline: u32, f: u32, input: Vec<u8>) -> js_sys::Promise;
		#[wasm_bindgen(js_name = glueUrl)]
		fn glue_url() -> String;
		#[wasm_bindgen(js_name = isolatePanic)]
		fn isolate_panic(message: &str);
	}

	static GLUE_URL: OnceLock<String> = OnceLock::new();

	pub fn spawn_isolated<I, O>(f: fn(I) -> O, input: I) -> JoinHandle<Result<O, IsolateError>>
	where
		I: Serialize + DeserializeOwned + Send + 'static,
		O: Serialize + DeserializeOwned + Send + 'static,
	{
		let input = postcard::to_allocvec(&input).expect("crossthreads: failed to serialize an isolated task's input");
		let trampoline: fn(usize, &[u8]) -> Vec<u8> = run_serialized::<I, O>;
		let glue = GLUE_URL.get_or_init(glue_url);
		let output = isolate_run(&wasm_bindgen::module(), glue, trampoline as usize as u32, f as usize as u32, input);
		spawn_local(async move {
			let output = JsFuture::from(output).await.map_err(|error| {
				IsolateError(error.dyn_ref::<js_sys::Error>().map_or_else(|| format!("{error:?}"), |e| e.message().into()))
			})?;
			Ok(postcard::from_bytes(&js_sys::Uint8Array::new(&output).to_vec())
				.expect("crossthreads: failed to deserialize an isolated task's output"))
		})
	}

	fn run_serialized<I: DeserializeOwned, O: Serialize>(f: usize, input: &[u8]) -> Vec<u8> {
		// SAFETY: `f` was a `fn(I) -> O` in an instance of this same module.
		let f = unsafe { std::mem::transmute::<usize, fn(I) -> O>(f) };
		let input = postcard::from_bytes(input).expect("crossthreads: failed to deserialize an isolated task's input");
		postcard::to_allocvec(&f(input)).expect("crossthreads: failed to serialize an isolated task's output")
	}

	/// Called by `worker.js` inside an isolate for each job.
	#[doc(hidden)]
	#[wasm_bindgen]
	pub fn __crossthreads_isolate_run(trampoline: u32, f: u32, input: Vec<u8>) -> Vec<u8> {
		// Report panic messages to the page; the trap that follows only says "unreachable".
		static HOOK: std::sync::Once = std::sync::Once::new();
		HOOK.call_once(|| {
			let default = std::panic::take_hook();
			std::panic::set_hook(Box::new(move |info| {
				isolate_panic(&info.to_string());
				default(info);
			}));
		});
		// SAFETY: `trampoline` was a `run_serialized::<I, O>` in an instance of this module.
		let trampoline = unsafe { std::mem::transmute::<usize, fn(usize, &[u8]) -> Vec<u8>>(trampoline as usize) };
		trampoline(f as usize, &input)
	}
}
