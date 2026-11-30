//! Native backend: a pool of OS threads sharing one `Executor`, and a thread-local
//! `LocalExecutor` that `block_on` (and so every pool thread) drives.

use crate::{JoinHandle, task};
use async_executor::{Executor, LocalExecutor};
use std::{
	future::{Future, pending},
	sync::Once,
	thread,
	time::Duration,
};

static POOL: Executor<'static> = Executor::new();

thread_local! {
	static LOCAL: LocalExecutor<'static> = const { LocalExecutor::new() };
}

/// Runs `future` on the thread pool, starting the pool on first use.
pub fn spawn_async<F>(future: F) -> JoinHandle<F::Output>
where
	F: Future + Send + 'static,
	F::Output: Send + 'static,
{
	static START: Once = Once::new();
	START.call_once(|| {
		for i in 0..available_parallelism() {
			thread::Builder::new()
				.name(format!("crossthreads-{i}"))
				.spawn(|| block_on(POOL.run(pending::<()>())))
				.expect("failed to spawn a pool thread");
		}
	});
	let (task, handle) = task(future);
	POOL.spawn(task).detach();
	handle
}

/// Runs `future` on the current thread. It does not need to be `Send`. Natively, local
/// tasks run while their thread is inside [`block_on`] or is a pool thread.
pub fn spawn_local<F>(future: F) -> JoinHandle<F::Output>
where
	F: Future + 'static,
	F::Output: 'static,
{
	let (task, handle) = task(future);
	LOCAL.with(|local| local.spawn(task).detach());
	handle
}

/// Runs your async entry point: natively it blocks until `future` is done (running local
/// tasks meanwhile); in the browser it spawns it on the page's event loop and returns.
pub fn run<F: Future<Output = ()> + 'static>(future: F) {
	block_on(future);
}

/// Runs this thread's ready [`spawn_local`] tasks without blocking, for code that owns its
/// own loop (e.g. once per frame). Returns `true` if it stopped with work still ready.
/// In the browser this does nothing: the event loop already runs local tasks.
pub fn tick() -> bool {
	#[cfg(feature = "tokio")]
	let _tokio = tokio_runtime().enter();
	LOCAL.with(|local| (0..TICK_BUDGET).all(|_| local.try_tick()))
}

/// The most local tasks one [`tick`] runs, so a task that keeps waking itself can't stall it.
const TICK_BUDGET: usize = 256;

/// Whether this thread is a browser isolate worker. Always `false` natively.
pub fn is_isolate() -> bool {
	false
}

pub fn block_on<F: Future>(future: F) -> F::Output {
	#[cfg(feature = "tokio")]
	let _tokio = tokio_runtime().enter();
	LOCAL.with(|local| futures_lite::future::block_on(local.run(future)))
}

/// Completes after `duration`, counted from this call.
pub fn sleep(duration: Duration) -> impl Future<Output = ()> + Send + 'static {
	futures_timer::Delay::new(duration)
}

/// How many threads can run in parallel (the size of the pool).
pub fn available_parallelism() -> usize {
	thread::available_parallelism().map_or(1, |n| n.get())
}

/// Whether spawned work can run in parallel with the current thread.
pub fn is_threaded() -> bool {
	true
}

/// Feature `tokio`: a small runtime whose context `block_on` enters, so Tokio-based futures
/// (reqwest, tokio::net, tokio::time) work. Its worker drives Tokio's I/O and timers.
#[cfg(feature = "tokio")]
fn tokio_runtime() -> &'static tokio::runtime::Runtime {
	static RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
		tokio::runtime::Builder::new_multi_thread()
			.worker_threads(1)
			.thread_name("crossthreads-tokio")
			.enable_all()
			.build()
			.expect("failed to start the Tokio runtime")
	});
	&RUNTIME
}
