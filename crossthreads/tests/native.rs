#![cfg(not(all(target_family = "wasm", target_os = "unknown")))]

use crossthreads::*;
use std::{
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::{Duration, Instant},
};

#[test]
fn spawn_and_join() {
	assert_eq!(block_on(spawn(|| 6 * 7)), 42);
	assert_eq!(block_on(spawn_async(async { 1 + 1 })), 2);
}

#[test]
fn spawned_work_runs_on_other_threads() {
	let main = std::thread::current().id();
	assert_ne!(block_on(spawn(move || std::thread::current().id())), main);
}

#[test]
fn mutex_under_contention() {
	let counter = Arc::new(Mutex::new(0usize));
	let handles: Vec<_> = (0..16)
		.map(|_| {
			let counter = counter.clone();
			spawn_async(async move {
				for _ in 0..1000 {
					let mut guard = counter.lock().await;
					*guard += 1;
					yield_now().await; // hold the lock across a suspension point
				}
			})
		})
		.collect();
	handles.into_iter().for_each(block_on);
	assert_eq!(*counter.lock_blocking(), 16_000);
}

#[test]
fn channel_many_producers() {
	let (tx, rx) = unbounded();
	for i in 0..8 {
		let tx = tx.clone();
		spawn(move || (0..100).for_each(|j| tx.try_send(i * 100 + j).unwrap()));
	}
	drop(tx);
	let mut got: Vec<_> = std::iter::from_fn(|| rx.recv_blocking().ok()).collect();
	got.sort();
	assert_eq!(got, (0..800).collect::<Vec<_>>());
}

#[test]
fn local_tasks_run_inside_block_on() {
	let (tx, rx) = unbounded();
	block_on(async {
		let shared = Rc::new(std::cell::Cell::new(0)); // !Send
		let local = {
			let shared = shared.clone();
			spawn_local(async move { shared.set(rx.recv().await.unwrap()) }) // woken from the pool
		};
		spawn(move || tx.try_send(7).unwrap());
		local.await;
		assert_eq!(shared.get(), 7);
	});
}

#[test]
fn local_tasks_on_pool_threads() {
	let v = spawn_async(async {
		let rc = Rc::new(3);
		spawn_local(async move { *rc * 2 }).await
	});
	assert_eq!(block_on(v), 6);
}

#[test]
fn sleeps_run_concurrently() {
	let start = Instant::now();
	let handles: Vec<_> = (0..10).map(|_| spawn_async(sleep(Duration::from_millis(100)))).collect();
	handles.into_iter().for_each(block_on);
	let elapsed = start.elapsed();
	assert!(elapsed >= Duration::from_millis(100) && elapsed < Duration::from_millis(500), "{elapsed:?}");
}

#[test]
fn sleep_deadline_is_fixed_at_creation() {
	let start = Instant::now();
	let s = sleep(Duration::from_millis(50));
	std::thread::sleep(Duration::from_millis(60));
	block_on(s);
	assert!(start.elapsed() < Duration::from_millis(100));
}

#[test]
fn panics_propagate_and_pool_survives() {
	let bad = spawn(|| panic!("boom"));
	let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| block_on(bad))).unwrap_err();
	assert_eq!(err.downcast_ref::<&str>(), Some(&"boom"));
	let all: usize = (0..64).map(|i| spawn(move || i)).map(block_on).sum();
	assert_eq!(all, (0..64).sum());
}

#[test]
fn blocking_inside_a_pool_task() {
	let (tx, rx) = unbounded();
	spawn(move || tx.try_send(1).unwrap());
	assert_eq!(block_on(spawn(move || rx.recv_blocking().ok())), Some(1));
}

/// Counts drops, to see when a cancelled task's future is dropped.
struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
	fn drop(&mut self) {
		self.0.fetch_add(1, Ordering::SeqCst);
	}
}

#[test]
fn cancel_stops_a_running_task() {
	let (drops, finished) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
	let task = {
		let (guard, finished) = (DropCounter(drops.clone()), finished.clone());
		spawn_async(async move {
			let _guard = guard;
			sleep(Duration::from_millis(200)).await;
			finished.fetch_add(1, Ordering::SeqCst);
		})
	};
	std::thread::sleep(Duration::from_millis(20)); // let it start and reach the sleep
	assert_eq!(task.cancel(), None);
	std::thread::sleep(Duration::from_millis(300));
	assert_eq!(finished.load(Ordering::SeqCst), 0, "cancelled task kept running");
	assert_eq!(drops.load(Ordering::SeqCst), 1, "cancelled task's future was not dropped");
}

#[test]
fn cancel_after_finishing_returns_the_output() {
	let task = spawn(|| 5);
	std::thread::sleep(Duration::from_millis(50));
	assert_eq!(task.cancel(), Some(5));
}

#[test]
fn dropping_a_handle_detaches() {
	let (tx, rx) = unbounded();
	drop(spawn_async(async move {
		sleep(Duration::from_millis(20)).await;
		tx.send(1).await.unwrap();
	}));
	assert_eq!(rx.recv_blocking(), Ok(1));
}

#[test]
fn cancel_a_local_task() {
	block_on(async {
		let drops = Arc::new(AtomicUsize::new(0));
		let guard = DropCounter(drops.clone());
		let task = spawn_local(async move {
			let _guard = guard;
			std::future::pending::<()>().await;
		});
		yield_now().await;
		assert_eq!(task.cancel(), None);
		yield_now().await;
		yield_now().await;
		assert_eq!(drops.load(Ordering::SeqCst), 1);
	});
}

#[test]
fn tick_runs_local_tasks_from_a_frame_loop() {
	// Runs on its own thread so no other test's local tasks are involved.
	std::thread::spawn(|| {
		let done = Rc::new(std::cell::Cell::new(false));
		let flag = done.clone();
		spawn_local(async move {
			sleep(Duration::from_millis(30)).await; // woken by the timer thread
			flag.set(true);
		});
		let start = Instant::now();
		while !done.get() {
			tick(); // e.g. once per frame
			assert!(start.elapsed() < Duration::from_secs(2), "local task never finished");
			std::thread::sleep(Duration::from_millis(1));
		}
		// A task that always wakes itself can't make tick() spin forever.
		spawn_local(async {
			loop {
				yield_now().await;
			}
		});
		assert!(tick(), "tick should report remaining work");
	})
	.join()
	.unwrap();
}

#[test]
fn run_drives_the_entry_point() {
	let (tx, rx) = unbounded();
	run(async move { tx.send(spawn(|| 7).await).await.unwrap() });
	assert_eq!(rx.try_recv(), Ok(7)); // natively, run returns once the future is done
}

#[cfg(feature = "isolate")]
#[test]
fn spawn_isolated_runs_on_the_pool() {
	fn sum((a, b): (u64, u64)) -> u64 {
		(a..b).sum()
	}
	let handles: Vec<_> = (0..4).map(|i| spawn_isolated(sum, (i * 100, (i + 1) * 100))).collect();
	let total: u64 = handles.into_iter().map(|h| block_on(h).unwrap()).sum();
	assert_eq!(total, (0..400).sum());
}

#[cfg(feature = "isolate")]
#[test]
fn spawn_isolated_returns_panics_as_errors() {
	fn crash(_: ()) -> u8 {
		panic!("deliberate crash")
	}
	assert_eq!(block_on(spawn_isolated(crash, ())), Err(IsolateError("deliberate crash".into())));
}

#[cfg(feature = "tokio")]
#[test]
fn tokio_futures_run_under_crossthreads() {
	use tokio::io::{AsyncReadExt, AsyncWriteExt};
	block_on(async {
		tokio::time::sleep(Duration::from_millis(10)).await;
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let server = spawn_async(async move {
			let (mut sock, _) = listener.accept().await.unwrap();
			let mut buf = [0; 5];
			sock.read_exact(&mut buf).await.unwrap();
			sock.write_all(&buf).await.unwrap();
		});
		let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
		client.write_all(b"hello").await.unwrap();
		let mut buf = [0; 5];
		client.read_exact(&mut buf).await.unwrap();
		assert_eq!(&buf, b"hello");
		server.await;
	});
}
