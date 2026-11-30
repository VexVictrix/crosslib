# crosscomponent design

Load WebAssembly components (WASI 0.2 binaries included) and link them to each other at
runtime, with one Rust API natively and in the browser. Components are **untrusted**
(game mods, plugins): each one is sandboxed, and the host decides what it can reach.

| Backend | Selected when | Status |
|---|---|---|
| Native | not `wasm32-unknown-unknown` | working: wasmtime + wasmtime-wasi |
| Web | `wasm32-unknown-unknown` | planned: jco's transpiler compiled into the host |

A JavaScript SDK for browsers without a Rust host comes after the Rust web backend, as a
thin wrapper around it, so the linking rules live in one place.

## API

```rust
Runtime::new(Config) -> Result<Runtime>                   // !Send on every target
rt.host_func("game:api/world@1.0.0", "spawn", |args: &[Val]| -> Result<Vec<Val>, String>)
rt.load(name, &bytes).await -> Result<ComponentId>        // link + instantiate, uses rt's Config
rt.load_with(name, &bytes, Config).await                  // per-component sandbox
rt.call(id, "ns:pkg/iface", "func", &[Val]).await -> Result<Vec<Val>>
rt.run(id).await                                          // wasi:cli/run
rt.unload(id)                                             // Err(InUse) if others link to it
rt.unload_with_dependents(id) -> Vec<ComponentId>         // dependents first
rt.components(), rt.exports(id), rt.dependencies(id), rt.stdout(id), rt.stderr(id)
Val                                                       // dynamic component-model values
Config { args, env, stdout, stderr, fuel, max_memory }    // default: nothing granted
```

## Linking rules (same on every backend)

1. A component is linked when it is loaded. Each import resolves, in order, to:
   - `wasi:*`: the runtime's sandboxed WASI;
   - a **host interface** defined with `host_func`;
   - the **most recently loaded** component exporting a compatible interface.
   
   Anything else fails the load with `UnresolvedImport`, which names the missing interface
   or function. Links are fixed at load time: loading a newer provider later doesn't
   rewire components already loaded.
2. **Versions** are compared semver-style: `a:b/c@1.2.0` accepts `1.x`, `0.2.0` accepts
   `0.2.x`, `0.0.1` accepts only itself, and a missing version matches any version.
3. **Unloading** follows the recorded links. `unload` refuses while dependents exist, and
   `unload_with_dependents` removes the whole subtree. To swap out a mod, unload it with
   its dependents, then load the new version followed by the dependents again.
4. **Reentrancy:** a call chain may not re-enter a component that is already on the
   stack (A → B → A). That's `Error::Reentrant`, not a deadlock.
5. **Not yet supported:** resources (handles) crossing between components or between a
   component and a host interface, futures and streams, and functions imported at the top
   level of a component rather than through an interface. WASI's own resources work, because
   they never leave the component's sandbox.

## Sandbox

Default `Config`: no arguments, environment, preopened directories or network; stdout and
stderr are discarded; memory is capped at 64 MiB per linear memory. `fuel` limits the
instructions run per call into a component (a runaway guest gets `Error::OutOfFuel`).
A component that trapped is poisoned and can only be unloaded.

## Native

- One `wasmtime::Store` per component, so unloading a component frees it. The store and
  instance sit in an `Arc<Mutex<Slot>>`.
- An import provided by another component is defined with `Linker::func_new`: a closure
  that locks the provider's slot, refuels it, and calls the provider's `Func` with the same
  `wasmtime::component::Val`s. Without resources, values are plain data, so they can move
  between stores. `try_lock` failing is how reentrancy is detected.
- Host functions convert to and from `crosscomponent::Val`. An error returned by a host
  function, or by a nested component, is carried through the guest's trap as the original
  `Error`, so the outermost caller sees `Error::Host(..)` and not a wrapped trap.
- WASI is `wasmtime_wasi::p2::add_to_linker_sync` with a `WasiCtx` built from `Config`
  (sockets are denied by default; no address passes the default check).
- Fuel is always enabled on the engine; `fuel: None` means `u64::MAX` per call.
- The calls are synchronous inside `async fn`s. wasmtime-wasi drives its own Tokio, so don't
  call from a current-thread Tokio runtime.

## Web (plan)

The browser has no component model, so components are transpiled into JavaScript plus
core modules, as jco does. The first prototype keeps jco's semantics and avoids
reimplementing the canonical ABI.

1. **Transpile in-process.** `js-component-bindgen` (the Rust crate behind
   `jco transpile`) compiles to `wasm32-unknown-unknown`: about 3.9 MB of wasm, 1.1 MB
   gzipped, as measured. So the host needs no JS tooling or CDN. It runs with
   `instantiation_mode: Async`, and the generated JS is imported from a Blob URL, as in the
   proof of concept. A cargo feature can drop the transpiler for hosts that ship components
   already transpiled at build time.
2. **Types.** Converting between `Val` and JS values needs each function's signature (a JS
   number could be u32 or f32). Decode the component's WIT with `wit-parser` in Rust,
   which also gives the import list for link-time checks without instantiating.
3. **Values** follow jco's conventions:

   | WIT | JS |
   |---|---|
   | u64/s64 | BigInt |
   | records | objects with camelCase keys |
   | variants | `{tag, val}` |
   | enums | strings |
   | flags | objects of booleans |
   | `option<T>` | `T` or `undefined` |
   | `result` | a return value, or a thrown `ComponentError` |
   | `list<u8>` etc. | typed arrays |
4. **Imports.** The import object for a component maps interface names to JS objects.
   Host interfaces become `wasm_bindgen` closures that convert to `Val`, call the
   `HostFn` and convert back. Interfaces provided by other components are the provider's
   export objects, passed through directly with no conversion. Reentrancy and the
   dependency graph are tracked in Rust, as natively.
5. **WASI.** `@bytecodealliance/preview2-shim` (pinned version), with no filesystem or
   network capabilities granted. Mapping `Config` (args, env, stdout capture) onto it still
   needs checking. Replacing it with a Rust implementation of the WASI subset is a later
   option.
6. **Limits.** The browser can't interrupt wasm, and it can't count fuel. Because we hold
   each core module's bytes before instantiating, two things are possible:
   - **memory:** rewrite the memory section's maximum;
   - **fuel:** inject metering into the core module (a counter decremented per block that
     traps at zero).

   Until then `fuel`/`max_memory` are native-only, and the robust browser answer for a
   runaway mod is a runtime in a worker that can be terminated (crossthreads).
7. **Unloading** drops the instance's JS objects; the GC frees them.

## Constraints that shape it

- **`Runtime` is `!Send` everywhere,** because in the browser it holds JS objects. It's
  `!Send` natively too, so code that compiles on one target compiles on all (as in
  crossthreads). Host functions are `Send + Sync`, because wasmtime requires it.
- **Async API, synchronous guest calls.** Browser instantiation is async, so `load` and
  `call` are `async fn`s everywhere. Guest code itself is synchronous (no WASI 0.3 yet).
- **Untrusted by default.** Nothing is granted unless `Config` grants it. Limits that a
  backend can't enforce are documented, never silently claimed.

## Roadmap

1. ✅ Native backend, dynamic linking, unloading, sandbox config, fixtures + tests.
2. Web backend as above, with the same `tests/` scenarios run in headless Chromium
   (shared fixtures in `fixtures/`).
3. Resources across components: one handle table per runtime, mediated by the host.
   Typed bindings over `Val` (a `bindgen!`-style macro from WIT).
4. Browser limits (metering and memory rewriting), and an optional worker-isolated runtime.
5. JS SDK (npm) wrapping the web backend.
6. Component-model async / WASI 0.3.
