# CrossThreads
Async tasks on a thread pool with one API on native platforms and in the browser. Locks and
channels are re-exported from `async-lock` and `async-channel`.

```rust
use crossthreads::{spawn, spawn_async, unbounded, Mutex, sleep};
use std::{sync::Arc, time::Duration};

let counter = Arc::new(Mutex::new(0));
let (tx, rx) = unbounded();
for i in 0..4 {
    let (counter, tx) = (counter.clone(), tx.clone());
    spawn_async(async move {
        sleep(Duration::from_millis(10)).await;
        *counter.lock().await += 1;
        tx.send(i).await.unwrap();
    });
}
drop(tx);
while let Ok(i) = rx.recv().await { /* ... */ }
let answer = spawn(|| 6 * 7).await;
```

Start your async code with `crossthreads::run(async_main)`: natively it blocks until done,
in the browser it runs on the page's event loop. If you own the loop (a game's frame loop),
call `crossthreads::tick()` once per frame instead. `JoinHandle::cancel()` stops a task.

With feature `isolate`, `spawn_isolated(f, input)` runs serde-typed jobs in parallel even in
browsers without `SharedArrayBuffer`, and returns a panic as `Err(IsolateError)`.

In the browser there are two build variants:

- **Threaded** (nightly, `+atomics` plus shared-memory linker flags, cross-origin isolated
  page): the pool is a set of Web Workers sharing the module's memory.
- **Single-threaded** (any toolchain, any page): everything runs on the page's thread.

`web-demo/` builds both, serves them, and runs a browser check suite. See
[DESIGN.md](DESIGN.md) for build flags and trade-offs.

Feature `tokio` enters a small Tokio runtime on crossthreads' threads, so Tokio-based futures
(reqwest, tokio::net, tokio::time) work under its executor.
