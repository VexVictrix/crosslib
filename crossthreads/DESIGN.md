# crossthreads design

Async tasks on a thread pool, with one API natively and in the browser. Locks and channels
come from `async-lock` and `async-channel`; the native pool is `async-executor`. This crate
adds per-platform threads, timers, isolates and glue (`lib.rs`, `native.rs`, `web.rs`,
`worker.js`).

| Backend | Selected when | `spawn`/`spawn_async` run on |
|---|---|---|
| Native | not `wasm32-unknown-unknown` | OS threads sharing one `async_executor::Executor` |
| Web, single | wasm without `+atomics` | the current thread |
| Web, threaded | wasm with `+atomics` (nightly) | Web Workers sharing one queue on a shared memory |

## API

```rust
run(async_main)                                // native: block_on; browser: spawn_local + return
spawn(f) / spawn_async(fut) -> JoinHandle<T>   // Send work on the pool
spawn_local(fut)            -> JoinHandle<T>   // !Send work on the current thread
tick() -> bool                                 // run ready local tasks once (frame loops); no-op in browsers
block_on(fut)                                  // native + threaded web (panics on the main thread)
JoinHandle<T>: Future<Output = T>              // re-raises panics natively; drop = detach
  .cancel() -> Option<T>                       // stop the task; Some(output) if it already finished
spawn_isolated(fn(I) -> O, I) -> JoinHandle<Result<O, IsolateError>>   // feature "isolate"
is_isolate()                                   // true inside a browser isolate
sleep(Duration) -> impl Future + Send          // deadline fixed at the call
yield_now(), available_parallelism(), is_threaded()
Mutex, MutexGuard, RwLock                      // async-lock
unbounded(), bounded(n), Sender, Receiver      // async-channel
```

## Constraints that shape it

1. **The browser main thread can never block.** `Atomics.wait` traps there, and std's
   mutexes call it when contended. So every waiting operation is async, `block_on` asserts
   it is on a worker, and on threaded builds nothing the main thread touches may take a std
   mutex (see "Web, threaded").
2. **Shared memory is a per-build choice.** A module built with atomics needs
   `SharedArrayBuffer`, which needs a cross-origin isolated page (COOP `same-origin` +
   COEP `require-corp`). Sites ship both builds and pick with `self.crossOriginIsolated`.
3. **`Send` bounds apply everywhere**, even single-threaded, so code that compiles on one
   backend compiles on all.

## Tasks, cancellation and the entry point

- Every spawned future is wrapped by `task()`: it races the future against a cancel oneshot,
  catches panics, and sends the output to the `JoinHandle` over another oneshot.
  `cancel()` fires the first one, so the task stops the next time it is polled, and its
  future is dropped on the thread running it. Dropping the handle drops the sender, which
  the task treats as "detached, never cancelled".
- `run(async_main)` is the portable entry point. Natively it blocks while driving local
  tasks; in the browser it spawns on the event loop and returns. Code that owns its loop
  (a game's frame loop on the native main thread) calls `tick()` once per frame instead.

## Native

- The pool is `available_parallelism()` threads, started on first `spawn_async`, each
  running `block_on(POOL.run(pending()))`.
- `spawn_local` uses a thread-local `LocalExecutor`, driven by `block_on` (`LOCAL.run`) and
  by `tick()` (up to 256 `try_tick`s). So local tasks run in `block_on`, on pool threads, or
  when you `tick()`.
- `sleep` is `futures-timer`. Feature `tokio` enters a 1-thread Tokio runtime in `block_on`
  and `tick`, so Tokio-based futures (reqwest) work under this executor.

## Web

- `spawn_local` is `wasm_bindgen_futures::spawn_local`, and `sleep` is the calling thread's
  `setTimeout` reporting back over a oneshot (so it stays `Send`).
- **Threaded.** The first `spawn_async` starts `hardwareConcurrency` workers through
  `worker.js`. Each one imports the app's wasm-bindgen JS, instantiates the module on the
  shared memory, and runs a loop *on its JS event loop*: pop an `async_task::Runnable`
  from a lock-free `ConcurrentQueue` and run it, wait as a sleeper when the queue is empty,
  and yield a `MessageChannel` macrotask every 64 tasks. So promises, timers and
  `spawn_local` keep working inside workers.
- **No std mutex on the main thread.** async-executor and event-listener's std mode both use
  `std::sync::Mutex`, and a contended lock traps the main thread (this happened in testing).
  So the threaded pool is built from `async-task` + `concurrent-queue` instead, and
  event-listener (under async-lock and async-channel) gets its `critical-section` feature.
  crossthreads supplies the critical section: one re-entrant spin lock, which also guards
  the sleeper list. This is the same choice std makes for its wasm allocator.
- **Finding the app's JS file**: `glueUrl()` reads it off the call stack (Rust calls it
  through a shim in the glue).
- Workers get the page URL as `crossthreadsBaseURI`, so crossfetch resolves relative URLs
  against the page.

## Isolates (`spawn_isolated`, feature `isolate`)

- In both browser builds, a job runs in an isolate: a worker with its **own instance and
  memory** of the app's module. So jobs are parallel even without `SharedArrayBuffer`, and
  a crash stays inside its isolate.
- A plain `fn` pointer is a function-table index, and it is the same in every instance of
  the module. A job is sent as two indices, a monomorphized trampoline
  `run_serialized::<I, O>` and `f`, plus the input encoded with postcard. The isolate runs
  `trampoline(f, input)` and returns the encoded output.
- `worker.js` keeps up to `hardwareConcurrency` isolates and queues jobs for idle ones. A
  Rust panic hook in the isolate reports the panic message before the trap. The job then
  resolves to `Err(IsolateError(message))`, and that worker is replaced.
- Natively, `spawn_isolated` runs on the pool and turns a panic into `IsolateError`, so
  callers handle failures the same way everywhere.

## Building the threaded variant

```sh
RUSTFLAGS="-C target-feature=+atomics,+bulk-memory,+mutable-globals \
  -C link-arg=--shared-memory -C link-arg=--import-memory -C link-arg=--max-memory=1073741824 \
  -C link-arg=--export=__wasm_init_tls -C link-arg=--export=__tls_size \
  -C link-arg=--export=__tls_align -C link-arg=--export=__tls_base" \
cargo +nightly build --release --target wasm32-unknown-unknown -Z build-std=panic_abort,std
wasm-bindgen --target web --out-dir pkg-threads target/wasm32-unknown-unknown/release/app.wasm
```

Without the linker flags the module gets an ordinary memory and wasm-bindgen silently emits
single-threaded glue. `web-demo/` builds both variants (`build.sh`), serves them with or
without isolation (`serve.py`), and runs a check suite (`index.html`).

## Known limits

- **Isolates run your start-up code.** `#[wasm_bindgen(start)]` also runs when an isolate
  instantiates the module. Return early when `crossthreads::is_isolate()` is true.
- Isolated jobs are synchronous `fn(I) -> O` with no captures. Cancelling one stops waiting
  for it, but the isolate still finishes the job.
- **Threaded builds set the program's critical-section implementation.** That conflicts with
  any other crate that also sets one.
- `async-channel`'s `send_blocking`/`recv_blocking` and `async-lock`'s `lock_blocking` are
  compiled out on every wasm target. Use `block_on(rx.recv())` etc. in workers.
- `sleep` on a worker can't fire while that worker is blocked in `block_on`.
- Outside isolates, wasm builds abort on panic, so `JoinHandle` only re-raises panics natively.
- Cancellation takes effect at the task's next poll. A running `spawn(f)` closure can't be
  interrupted.
- The pool can't be resized or shut down. `glueUrl()` relies on script URLs in `Error.stack`.
- Verified natively (19 tests) and in Chromium (web-demo: 18 checks threaded, 6 full runs
  clean; 16 checks single). Not yet tested in Firefox or Safari.
