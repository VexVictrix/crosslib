//! Async tasks on a thread pool, with one API on native platforms and in the browser.
//!
//! Executors, locks and channels come from `async-executor`, `async-lock` and
//! `async-channel`; this crate adds the per-platform threads, timers and glue.
//! See `DESIGN.md` for the backends and their trade-offs.

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[path = "native.rs"]
mod backend;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[path = "web.rs"]
mod backend;

pub use async_channel::{Receiver, Sender, bounded, unbounded};
pub use async_lock::{Mutex, MutexGuard, RwLock};
/// Lets the other tasks on this executor run before continuing.
pub use futures_lite::future::yield_now;

pub use backend::{available_parallelism, is_isolate, is_threaded, run, sleep, spawn_async, spawn_local, tick};

/// Runs `future` to completion, blocking the current thread. Natively it also runs this
/// thread's [`spawn_local`] tasks while it waits. In the browser it exists only in threaded
/// builds, and panics on the main thread, which is never allowed to block.
#[cfg(any(not(all(target_family = "wasm", target_os = "unknown")), target_feature = "atomics"))]
pub use backend::block_on;

use futures_channel::oneshot;
use futures_lite::FutureExt;
use std::{
	future::{Future, pending},
	panic::{AssertUnwindSafe, resume_unwind},
	pin::Pin,
	task::{Context, Poll},
	thread,
};

/// Runs `f` on the thread pool.
pub fn spawn<F, T>(f: F) -> JoinHandle<T>
where
	F: FnOnce() -> T + Send + 'static,
	T: Send + 'static,
{
	spawn_async(async move { f() })
}

/// Runs `f(input)` in parallel, isolated from the rest of the program. Also parallel in
/// browsers without `SharedArrayBuffer`.
///
/// In the browser it runs in an isolate: a worker with its own instance of this module, so
/// `f` is a plain function (no captures) and `input`/output are serde types sent as bytes.
/// Natively it runs on the thread pool. Either way a panic in `f` comes back as an
/// [`IsolateError`] instead of taking the caller down.
#[cfg(feature = "isolate")]
pub fn spawn_isolated<I, O>(f: fn(I) -> O, input: I) -> JoinHandle<Result<O, IsolateError>>
where
	I: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
	O: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
{
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	return backend::spawn_isolated(f, input);
	#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
	spawn(move || {
		std::panic::catch_unwind(AssertUnwindSafe(|| f(input))).map_err(|panic| {
			let message = panic.downcast_ref::<&str>().map(|s| s.to_string());
			IsolateError(message.or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_default())
		})
	})
}

/// An isolated task panicked (or its isolate failed to start). Holds the panic message.
#[cfg(feature = "isolate")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolateError(pub String);

#[cfg(feature = "isolate")]
impl std::fmt::Display for IsolateError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "isolated task failed: {}", self.0)
	}
}

#[cfg(feature = "isolate")]
impl std::error::Error for IsolateError {}

/// A spawned task's output. Await it to get the output; a panic in the task is re-raised
/// there (natively; the browser aborts on panic). Dropping the handle lets the task keep
/// running; [`cancel`](JoinHandle::cancel) stops it.
pub struct JoinHandle<T> {
	result: oneshot::Receiver<thread::Result<T>>,
	cancel: oneshot::Sender<()>,
}

impl<T> JoinHandle<T> {
	/// Stops the task the next time it is polled, dropping its future on the thread running
	/// it. Returns the output if the task had already finished. A closure passed to
	/// [`spawn`] can't be interrupted once it has started.
	pub fn cancel(self) -> Option<T> {
		let JoinHandle { mut result, cancel } = self;
		let _ = cancel.send(());
		match result.try_recv() {
			Ok(Some(Ok(value))) => Some(value),
			Ok(Some(Err(panic))) => resume_unwind(panic),
			_ => None,
		}
	}
}

impl<T> Future for JoinHandle<T> {
	type Output = T;

	fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
		self.result.poll(cx).map(|result| match result {
			Ok(Ok(value)) => value,
			Ok(Err(panic)) => resume_unwind(panic),
			Err(oneshot::Canceled) => panic!("crossthreads: the task was dropped before it finished"),
		})
	}
}

/// Wraps `future` so it can be cancelled and delivers its output, or its panic, to the
/// returned handle.
fn task<F: Future>(future: F) -> (impl Future<Output = ()>, JoinHandle<F::Output>) {
	let (result_tx, result) = oneshot::channel();
	let (cancel, cancel_rx) = oneshot::channel::<()>();
	let task = async move {
		let cancelled = async {
			if cancel_rx.await.is_err() {
				pending::<()>().await; // handle dropped: detached, never cancelled
			}
			None
		};
		let finished = async { Some(AssertUnwindSafe(future).catch_unwind().await) };
		if let Some(output) = cancelled.or(finished).await {
			let _ = result_tx.send(output);
		}
	};
	(task, JoinHandle { result, cancel })
}
