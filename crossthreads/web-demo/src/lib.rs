//! Runs crossthreads' behaviour checks in the browser. `index.html` calls `run_checks`.

use crossthreads::*;
use std::{
	collections::HashSet,
	future::Future,
	rc::Rc,
	sync::{Arc, Mutex as StdMutex},
	time::Duration,
};
use wasm_bindgen::prelude::wasm_bindgen;
use web_time::Instant;

const THREADED_BUILD: bool = cfg!(target_feature = "atomics");

/// Runs every check and returns one line per check: `PASS name: detail` or `FAIL ...`.
#[wasm_bindgen]
pub async fn run_checks() -> Vec<String> {
	let mut out = Vec::new();
	record(&mut out, "backend", backend()).await;
	record(&mut out, "spawn", async { ok(spawn(|| 6 * 7).await == 42, "spawn(|| 6 * 7) == 42") }).await;
	record(&mut out, "threads", threads_used()).await;
	record(&mut out, "parallel speedup", speedup()).await;
	record(&mut out, "mutex", mutex()).await;
	record(&mut out, "channel", channel_to_main()).await;
	record(&mut out, "sleep on main", sleep_main()).await;
	record(&mut out, "sleep in pool task", sleep_pool()).await;
	record(&mut out, "spawn_local on main", local_main()).await;
	record(&mut out, "spawn_local in worker", local_worker()).await;
	record(&mut out, "cancel", cancel()).await;
	record(&mut out, "tick / is_isolate on main", async { ok(!tick() && !is_isolate(), "tick() is a no-op and is_isolate() is false on the page") }).await;
	record(&mut out, "spawn_isolated", isolated()).await;
	record(&mut out, "isolate crash recovery", isolate_crash()).await;
	record(&mut out, "crossfetch on main", fetch_main()).await;
	record(&mut out, "crossfetch in pool task", fetch_pool()).await;
	#[cfg(target_feature = "atomics")]
	{
		record(&mut out, "block_on in worker", block_in_worker()).await;
		record(&mut out, "blocking recv in worker", recv_blocking_in_worker()).await;
	}
	out
}

type Check = Result<String, String>;

async fn record(out: &mut Vec<String>, name: &str, check: impl Future<Output = Check>) {
	let start = Instant::now();
	let line = match check.await {
		Ok(detail) => format!("PASS {name}: {detail} ({:?})", start.elapsed()),
		Err(detail) => format!("FAIL {name}: {detail}"),
	};
	web_sys_log(&line);
	out.push(line);
}

#[wasm_bindgen]
extern "C" {
	#[wasm_bindgen(js_namespace = console, js_name = log)]
	fn web_sys_log(s: &str);

}

fn ok(cond: bool, detail: impl Into<String>) -> Check {
	if cond { Ok(detail.into()) } else { Err(detail.into()) }
}

async fn backend() -> Check {
	let detail = format!(
		"threaded build={THREADED_BUILD}, is_threaded={}, available_parallelism={}",
		is_threaded(),
		available_parallelism()
	);
	ok(is_threaded() == THREADED_BUILD, detail)
}

fn busy(ms: u64) {
	let start = Instant::now();
	while start.elapsed() < Duration::from_millis(ms) {}
}

async fn threads_used() -> Check {
	let ids = Arc::new(StdMutex::new(HashSet::new()));
	let handles: Vec<_> = (0..16)
		.map(|_| {
			let ids = ids.clone();
			spawn(move || {
				busy(20);
				ids.lock().unwrap().insert(format!("{:?}", std::thread::current().id()));
			})
		})
		.collect();
	for h in handles {
		h.await;
	}
	let n = ids.lock().unwrap().len();
	let expected = if THREADED_BUILD { n > 1 } else { n == 1 };
	ok(expected, format!("16 tasks ran on {n} distinct thread(s)"))
}

fn work(rounds: u64) -> u64 {
	let mut x = 0x9e3779b97f4a7c15u64;
	for i in 0..rounds {
		x ^= x << 13;
		x ^= x >> 7;
		x ^= x << 17;
		x = x.wrapping_add(i);
	}
	x
}

async fn speedup() -> Check {
	// The first round is slow everywhere while the engine compiles and tiers up the wasm
	// code, so only the second (warm) round is measured.
	let _ = timed_round().await;
	let (serial, serial_time, parallel, parallel_time) = timed_round().await;
	let speedup = serial_time.as_secs_f64() / parallel_time.as_secs_f64();
	let detail = format!("warm run: serial {serial_time:?}, pool {parallel_time:?}, speedup {speedup:.2}x");
	let fast_enough = !THREADED_BUILD || available_parallelism() < 4 || speedup > 1.5;
	ok(serial == parallel && fast_enough, detail)
}

async fn timed_round() -> (u64, Duration, u64, Duration) {
	const TASKS: u64 = 8;
	const ROUNDS: u64 = 20_000_000;
	let start = Instant::now();
	let serial = (0..TASKS).map(|t| work(ROUNDS + t)).fold(0, |a, b| a ^ b);
	let serial_time = start.elapsed();

	let start = Instant::now();
	let handles: Vec<_> = (0..TASKS).map(|t| spawn(move || work(ROUNDS + t))).collect();
	let mut parallel = 0;
	for h in handles {
		parallel ^= h.await;
	}
	(serial, serial_time, parallel, start.elapsed())
}

async fn mutex() -> Check {
	let counter = Arc::new(Mutex::new(0u32));
	let handles: Vec<_> = (0..8)
		.map(|_| {
			let counter = counter.clone();
			spawn_async(async move {
				for _ in 0..500 {
					let mut guard = counter.lock().await;
					*guard += 1;
					yield_now().await; // hold the lock across a suspension point
				}
			})
		})
		.collect();
	for h in handles {
		h.await;
	}
	let total = *counter.lock().await;
	ok(total == 4000, format!("8 tasks x 500 increments = {total}"))
}

async fn channel_to_main() -> Check {
	let (tx, rx) = unbounded();
	for i in 0..8u32 {
		let tx = tx.clone();
		spawn(move || (0..100).for_each(|j| tx.try_send(i * 100 + j).unwrap()));
	}
	drop(tx);
	let mut got = Vec::new();
	while let Ok(v) = rx.recv().await {
		got.push(v);
	}
	got.sort();
	ok(got == (0..800).collect::<Vec<_>>(), format!("main thread received {} values from 8 senders", got.len()))
}

async fn sleep_main() -> Check {
	let start = Instant::now();
	sleep(Duration::from_millis(50)).await;
	let t = start.elapsed();
	ok(t >= Duration::from_millis(50) && t < Duration::from_millis(500), format!("slept {t:?}"))
}

async fn sleep_pool() -> Check {
	let t = spawn_async(async {
		let start = Instant::now();
		sleep(Duration::from_millis(50)).await;
		start.elapsed()
	})
	.await;
	ok(t >= Duration::from_millis(50) && t < Duration::from_millis(500), format!("slept {t:?}"))
}

async fn local_main() -> Check {
	let rc = Rc::new(21); // !Send
	let v = spawn_local(async move {
		sleep(Duration::from_millis(5)).await;
		*rc * 2
	})
	.await;
	ok(v == 42, "Rc-holding task on the main thread")
}

async fn local_worker() -> Check {
	let v = spawn_async(async {
		spawn_local(async {
			let rc = Rc::new(3);
			sleep(Duration::from_millis(10)).await;
			*rc * 2
		})
		.await
	})
	.await;
	ok(v == 6, "Rc-holding task spawned from a pool task")
}

async fn cancel() -> Check {
	use std::sync::atomic::{AtomicBool, Ordering};
	let finished = Arc::new(AtomicBool::new(false));
	let task = {
		let finished = finished.clone();
		spawn_async(async move {
			sleep(Duration::from_millis(100)).await;
			finished.store(true, Ordering::SeqCst);
		})
	};
	sleep(Duration::from_millis(10)).await;
	let early = task.cancel();
	sleep(Duration::from_millis(200)).await;
	let done = spawn(|| 5);
	sleep(Duration::from_millis(20)).await;
	let late = done.cancel();
	ok(
		early.is_none() && !finished.load(Ordering::SeqCst) && late == Some(5),
		format!("cancelled sleeper never finished; cancel after finishing returned {late:?}"),
	)
}

fn isolated_work((rounds, t): (u64, u64)) -> u64 {
	work(rounds + t)
}

async fn isolated() -> Check {
	const TASKS: u64 = 8;
	const ROUNDS: u64 = 20_000_000;
	let serial = (0..TASKS).map(|t| work(ROUNDS + t)).fold(0, |a, b| a ^ b);
	let round = || async {
		let start = Instant::now();
		let handles: Vec<_> = (0..TASKS).map(|t| spawn_isolated(isolated_work, (ROUNDS, t))).collect();
		let mut out = 0;
		for h in handles {
			out ^= h.await.expect("isolated job failed");
		}
		(out, start.elapsed())
	};
	let _ = round().await; // warm-up: starts the workers and tiers up their code
	let start = Instant::now();
	std::hint::black_box((0..TASKS).map(|t| work(std::hint::black_box(ROUNDS + t))).fold(0, |a, b| a ^ b));
	let serial_time = start.elapsed();
	let (parallel, parallel_time) = round().await;
	let speedup = serial_time.as_secs_f64() / parallel_time.as_secs_f64();
	let fast_enough = available_parallelism_hint() < 4 || speedup > 1.5;
	ok(
		serial == parallel && fast_enough,
		format!("8 jobs: serial {serial_time:?}, isolated {parallel_time:?}, speedup {speedup:.2}x"),
	)
}

/// Isolates parallelise even single-threaded builds, so use the browser's core count.
fn available_parallelism_hint() -> usize {
	#[wasm_bindgen(inline_js = "export function cores() { return navigator.hardwareConcurrency ?? 1; }")]
	extern "C" {
		fn cores() -> u32;
	}
	cores() as usize
}

fn crash(_: u32) -> u32 {
	panic!("deliberate crash inside an isolate")
}

async fn isolate_crash() -> Check {
	let crashed = spawn_isolated(crash, 0).await;
	let after: Vec<_> = (0..16u64).map(|t| spawn_isolated(isolated_work, (1000, t))).collect();
	let mut ok_jobs = 0;
	for h in after {
		ok_jobs += h.await.is_ok() as u32;
	}
	let message = crashed.as_ref().err().map(|e| e.0.clone()).unwrap_or_default();
	ok(
		message.contains("deliberate crash") && ok_jobs == 16,
		format!("crash came back as Err({message:?}); 16 later jobs succeeded on a replacement worker"),
	)
}

const PAGE_TITLE: &str = "<title>crossthreads checks</title>";

async fn fetch_main() -> Check {
	let page = crossfetch::fetch_string("index.html").await.map_err(|e| e.to_string())?;
	ok(page.contains(PAGE_TITLE), format!("fetched index.html ({} bytes)", page.len()))
}

async fn fetch_pool() -> Check {
	// The fetch future is Send, so it can run on the pool. Relative URLs resolve against the
	// page even inside a worker.
	let (page, missing) = spawn_async(async {
		(crossfetch::fetch_string("index.html").await, crossfetch::fetch("missing.txt").await)
	})
	.await;
	let page = page.map_err(|e| e.to_string())?;
	let missing_is_404 = matches!(missing, Err(crossfetch::Error::Status(404)));
	ok(
		page.contains(PAGE_TITLE) && missing_is_404,
		format!("index.html ({} bytes) and missing.txt -> {missing:?}", page.len()),
	)
}

#[cfg(target_feature = "atomics")]
async fn block_in_worker() -> Check {
	// Blocks one worker until another worker finishes a task.
	let v = spawn(|| block_on(spawn(|| 5))).await;
	ok(v == 5, "block_on(JoinHandle) inside a pool worker")
}

#[cfg(target_feature = "atomics")]
async fn recv_blocking_in_worker() -> Check {
	let (tx, rx) = unbounded();
	let receiver = spawn(move || block_on(rx.recv()).ok());
	sleep(Duration::from_millis(20)).await;
	tx.try_send("hello").unwrap();
	let v = receiver.await;
	ok(v == Some("hello"), "worker blocked in block_on(recv), woken by the main thread")
}
