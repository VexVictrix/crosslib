# crosscomponent design

Load WebAssembly components (WASI 0.2 binaries included) and link them to each other at
runtime, with one Rust API natively and in the browser. Components are **untrusted**
(game mods, plugins): each one is sandboxed, and the host decides what it can reach.

| Backend | Selected when | Status |
|---|---|---|
| Native | not `wasm32-unknown-unknown` | working: wasmtime + wasmtime-wasi |
| Web | `wasm32-unknown-unknown` | working: jco's transpiler compiled into the host (or components pre-transpiled ahead of time) + preview2-shim |

`transpile/` is the crate `crosscomponent-transpile`, the browser backend's transpiler. It
also transpiles components ahead of time, for browser hosts built without it. `js/` is the
JavaScript SDK (npm package `crosscomponent`): the browser backend compiled
with wasm-bindgen behind a JS API, so the linking rules live in one place.

## API

```rust
Runtime::new(Config) -> Result<Runtime>                   // !Send on every target
rt.host_func("game:api/world@1.0.0", "spawn", |args: &[Val]| -> Result<Vec<Val>, String>)
rt.host_func_with_caller(iface, "spawn", |caller: ComponentId, args| ..)  // knows who calls
rt.host_func_async(iface, "load", |caller, args| async { .. })  // guest waits (JSPI in browsers)
rt.caller() -> Caller                                     // Copy + Send; caller.call(..).await
                                                          // calls in while a call is suspended
rt.host_resource("game:api/world@1.0.0", "entity", |rep| ..) -> ResourceType  // + host_funcs
                                                          // "[constructor]entity", "[method]entity.x", ...
ResourceType::own(rep) / ::borrow(rep) -> Val             // handles: Val::Resource(Resource)
rt.load(name, &bytes).await -> Result<ComponentId>        // link + instantiate, uses rt's Config
rt.load_with(name, &bytes, Config).await                  // per-component sandbox
rt.call(id, "ns:pkg/iface", "func", &[Val]).await -> Result<Vec<Val>>
rt.run(id).await                                          // wasi:cli/run
rt.load_all(&[(name, &bytes)]).await -> Vec<ComponentId>  // a batch, in dependency order
rt.load_all_with(&[(name, &bytes, Config)]).await
rt.set_provider("ns:pkg/iface", Some("name"))             // choose among exporters
rt.reload(id, &bytes).await                               // same id; dependents re-linked
inspect(&bytes) -> ComponentInfo                          // imports/exports (+ functions), without loading
rt.forward_interface(iface, &funcs, |caller, func, args| async { .. })  // provide it elsewhere
crosscomponent_transpile::pretranspile(&bytes)         // for browsers, ahead of time
rt.unload(id)                                             // Err(InUse) if others link to it
rt.unload_with_dependents(id) -> Vec<ComponentId>         // dependents first
rt.components(), rt.exports(id), rt.dependencies(id), rt.stdout(id), rt.stderr(id)
set_wasi_shim_url(url)                                    // browser: where WASI comes from
set_jco_runtime_url(Some(url))                            // browser: share jco's runtime (opt-in)
bindgen!({ path: "wit", world: "w" })                     // typed bindings (below)
Val                                                       // dynamic component-model values
Val::Bytes(Vec<u8>)                                       // list<u8>, without a Val per byte
Config { args, env, stdout, stderr, fuel, max_memory, timeout, allow_imports, blocking_sleeps }  // default: nothing granted
```

## Linking rules (same on every backend)

1. A component is linked when it is loaded. Each import resolves, in order, to:
   - `wasi:*`: the runtime's sandboxed WASI;
   - a **host interface** defined with `host_func`;
   - the component chosen with `set_provider`, by name, if any;
   - otherwise the **most recently loaded** (highest id) component exporting a compatible
     interface.
   
   Anything else fails the load with `UnresolvedImport`, which names the missing interface
   or function. Links are fixed at load time: loading a newer provider later doesn't
   rewire components already loaded.
2. **Versions** are compared semver-style: `a:b/c@1.2.0` accepts `1.x`, `0.2.0` accepts
   `0.2.x`, `0.0.1` accepts only itself, and a missing version matches any version.
3. **Permissions.** With `Config::allow_imports`, every import must match a pattern.
   - **Patterns:** an interface (`game:api/world`, versions as above), a package or
     namespace (`wasi:cli/*`, `wasi:*`), a top-level function by name, or `*`.
   - **Failure:** anything else fails the load with `Error::Denied`, before compiling.
   - **Shared:** the check is in `lib.rs` on top of `inspect`, so it's identical on both
     backends. `Config::allow_imports(&[..])` adds the WASI interfaces that Rust's
     standard library imports.
4. **Batches.** `load_all` reads each component with `inspect`. It orders the batch so
   that a component loads after the batch member it imports from (host interfaces don't
   count), keeping the given order where it's free.
   - **Ambiguity:** several possible providers in the batch is `Error::Ambiguous`, unless
     `set_provider` chose one.
   - **Cycles:** an import cycle is `Error::Cycle`.
   - **Failure:** if a member fails, the ones already loaded are unloaded.
5. **Reloading.** `reload(id, bytes)` unloads the component and everything depending on
   it, then loads them again in id order. A provider always has a lower id than its
   dependents. The component gets the new bytes, keeps its id, name and `Config`, and the
   dependents relink to it.
   - **Failure:** if anything fails to load, all of them are restored from their previous
     bytes and the error is returned.
   - **State:** the reloaded components start over.
   - **Memory:** the runtime keeps every loaded component's bytes for this.
6. **Unloading** follows the recorded links. `unload` refuses while dependents exist, and
   `unload_with_dependents` removes the whole subtree. To swap out a mod, unload it with
   its dependents, then load the new version followed by the dependents again.
7. **Reentrancy:** a call chain may not re-enter a component that is already on the
   stack (A → B → A). That's `Error::Reentrant`, not a deadlock. While a call is suspended
   in an async host function, the runtime accepts other calls (`Runtime::caller`), and the
   same rule applies: a component on the suspended stack is busy.
8. **Resources** exported by a component can be used by any component linked to it:
   - constructors, methods and statics;
   - `own` and `borrow` handles, including inside records, lists, options and results;
   - passing through components that don't own them (a relay).

   A resource lives in its owner. Everyone else holds a stand-in, and dropping the last
   stand-in runs the owner's destructor. When a component is unloaded, the resources it
   still holds are dropped in their owners.
9. **Top-level functions.** Functions a world imports directly (`import log: func(..)`)
   come from the host's `""` interface: `rt.host_func("", "log", ..)`. Functions it
   exports directly are called with `rt.call(id, "", "run", ..)`. Typed bindings put
   them in a root `Host` trait / `Exports`. Top-level imports are only linked to the host,
   never to another component's top-level exports.
10. **Host resources.** `host_resource` defines a resource type in a host interface.
   - **Handles:** `Val::Resource` values carrying a `u32` rep that the host chooses
     (an id, or an index into its own table).
   - **Functions:** ordinary `host_func`s under their WIT names, `[constructor]entity`,
     `[method]entity.move-by` (the first argument is `self`) and `[static]entity.spawn`.
   - **Drops:** the drop callback runs when a component drops its last owned handle. It
     also runs for handles still held when a component is unloaded: natively at once, in
     browsers when the garbage collector finds them.
   - **Ownership:** an owned handle given *to* the host, as an `own` parameter or a
     `Runtime::call` result, is the host's from then on, so no drop callback runs for it.
   - **Between components:** host handles pass between components as-is, because the type
     is the same everywhere.
   - **`Runtime::call`:** host handles can be passed in and returned.
11. **Component resources held by the host.** A `Runtime::call` result can be a
   component-defined resource: a `Val::Resource` the host now owns, with a
   `ResourceType` for that type and a `rep` the runtime assigned.
   - **Calls:** `Runtime::call` also calls a resource's functions by their WIT names
     (`[constructor]counter`, `[method]counter.get` with the handle first,
     `[static]counter.merge`).
   - **Using a handle:** passing the handle as `own` gives it away, to the owner or to any
     component that imports the type, and later uses fail with `Error::Type`. `borrow()`
     lends it instead.
   - **Clones and drops:** clones share the one resource, which is dropped in its owner
     when the last clone goes.
   - **`Val` is not `Send`** on any target, because in the browser a handle holds a JS
     object.
12. **Component resources in host functions.** A host interface can name a component's
   resource type by `use`-ing the interface that defines it
   (`use counters.{counter}`). The importing component imports that interface too, from
   the component that exports it, and both imports share the type.
   - **`own` parameters:** the host now holds the resource, as for a `Runtime::call`
     result. It outlives the component that gave it, and is dropped in its owner with
     the last clone.
   - **`borrow` parameters:** valid only until the host function returns. Using one
     afterwards fails with `Error::Type`.
   - **Results:** a held resource returned as `own` goes to the component, and the
     host's handle is spent.
   - **Keeping them:** host functions are `Send + Sync` and `Val` isn't `Send`, so keep
     held resources in a `thread_local`. Host functions run on the thread that called
     into the runtime.
13. **Not supported:**
   - a component passing *its own* resources to a component it imports. The importee
     would have to import the type from the importer, which is an import cycle, so the
     component model can't express it. Use a third component that owns the type, or the
     host;
   - futures and streams.

   WASI's own resources work, because they never leave the component's sandbox.

## Bytes (`Val::Bytes`)

`list<u8>` is the bulk-data type (buffers, images, encoded command streams), so it has its
own variant instead of a `Val::List` of `Val::U8`s, which costs a 32-byte `Val` and a branch
per byte, twice per crossing.

- **Results and host-function arguments:** a `list<u8>` is always `Val::Bytes`, even when
  empty. Natively that needs the WIT type, so lifting walks the value alongside its
  wasmtime `Type` (the export's results, or the import's `ComponentFunc` params).
- **Arguments and host-function results:** `Val::Bytes` and a `Val::List` of `Val::U8`s are
  both accepted for a `list<u8>`.
- **Typed bindings:** `Vec<u8>` converts to and from `Val::Bytes` directly
  (`IntoVal::list_into_val` / `FromVal::list_from_val`, overridden for `u8`).
- **Native, byte-shaped functions** (`native_fast.rs`): wasmtime's dynamic `Val` has no
  bytes form and builds one `Val::U8` per byte, about 30 ns per byte. So a function whose
  parameters are at most three `list<u8>` / `u32`, with no result or one `list<u8>` /
  `u32`, goes through wasmtime's typed API instead: `TypedFunc<(&[u8], u32), (Vec<u8>,)>`
  for `Runtime::call`, `LinkerInstance::func_wrap` for host functions. A `list<u8>` is
  then one copy into or out of the guest's memory.
  - **Shapes:** the 45 combinations are monomorphized by the `dispatch!` macro. `Shape::of`
    reads the function type, so which path a function takes is fixed by its WIT.
  - **Type errors:** arguments are checked against the shape before the guest is
    entered. A mistyped argument is `Error::Type`, and the component stays usable (on the
    dynamic path, a mistyped list element is caught inside wasmtime and poisons it).
  - **Measured** (release, provider-style fixture): echoing 1 MiB through the guest
    (`reverse`, in and out) went from 106 ms to 0.55 ms; guest → host → guest
    (`via-host`, four copies) from 244 ms to 0.79 ms; a 16-byte call from 3.6 µs to
    about 1 µs.
  - **Everything else** (records, nested lists, resources, other primitives) is dynamic,
    with `Val::Bytes` still saving the crate's own per-byte layer. To get the fast path,
    shape hot functions like `submit(cmds: list<u8>)` and encode structure in the bytes.
- **Browser cost:** jco passes `list<u8>` as a `Uint8Array`, so a crossing is one memcpy
  each way (`Uint8Array::from` / `to_vec`). A plain JS array is still accepted,
  converted element by element.
- **Between components:** values pass as wasmtime `Val`s natively and untouched in the
  browser, so this doesn't change component-to-component calls.

## Sandbox

Default `Config`: no arguments, environment, preopened directories or network; stdout and
stderr are discarded; memory is capped at 64 MiB per linear memory. `fuel` limits the
instructions run per call into a component (a runaway guest gets `Error::OutOfFuel`).
`timeout` limits the wall-clock time per call (`Error::Timeout`). It covers guests that
loop without a fuel limit and, natively, guests that sleep or wait in WASI, which fuel
doesn't see (a 3 s sleep under a fuel budget used to hold the host for the full 3 s).
Time spent in host functions counts. A synchronous host function isn't interrupted, but
the wait for an async one ends at the deadline (`Error::Timeout`), and the component is
poisoned. A component that trapped is poisoned and can only be unloaded.

## Native

- One `wasmtime::Store` per component, so unloading a component frees it. The store and
  instance sit in an `Arc<Mutex<Slot>>`.
- **Compile cache:** each runtime keeps the last 32 compiled `Component`s, keyed by the
  SHA-256 of their bytes, so loading the same component again skips Cranelift. For the
  provider fixture (release build), a load drops from about 34 ms to about 0.2 ms.
- An import provided by another component is defined with `Linker::func_new`: a closure
  that locks the provider's slot, refuels it, and calls the provider's `Func` with the same
  `wasmtime::component::Val`s. Without resources, values are plain data, so they can move
  between stores. `try_lock` failing is how reentrancy is detected.
- **Resources.** Resources can't cross stores. So where a component imports another's
  resource type, its linker defines a *proxy* type instead:
  `ResourceType::host_dynamic(key)`, with one `key` per owner resource type (`Keys`).
  - Each store has a proxy table: rep → `Handle` (owner component, owner slot, the
    owner's `ResourceAny`).
  - On every call between components, `Mover` walks the arguments and the results and
    translates each handle. It becomes the owner's `ResourceAny` in the owner's store, and
    a proxy everywhere else. `own` moves the table entry; `borrow` lends the owner's handle
    or a temporary proxy, which is removed after the call.
  - A proxy's destructor, and unloading the component that holds it, call
    `resource_drop` in the owner's store.
  - If a provider re-exports a third component's type, its `get_resource` is itself a
    proxy type. That maps back to the same key, so the type stays the same everywhere.
- **Resources in host interfaces.** A host interface that `use`s a component's resource
  type lists it as one of its resources, but the host doesn't define it. So `load` keeps
  the component's view of each imported resource type and the key it was linked to
  (`linked`), and links the `use`d type to the same key.
  - **Arguments:** `call_host` converts with a `Conv` for the calling component. An
    `own` takes the proxy entry into a `Held`. A `borrow` clones it into a `Held` that
    `call_host` empties when the host function returns (`lent`).
  - **Results:** they become proxies in the caller's store.
- **Host resources** are also `host_dynamic(key)` types: `Keys` entries are either a
  component's type or a host type with its drop callback.
  - **Linking:** a host interface's resources are defined in the linker with a
    destructor that calls the drop callback.
  - **Values:** `Conv::lower`/`Conv::lift` take the store, and convert
    `Val::Resource` to and from `ResourceDynamic`.
  - **Between components:** `Mover` passes host handles across with the same key and
    rep.
  - **Unload:** each store counts the owned host handles it holds (`held`), so unloading
    a component calls the drop callback for each one left.
- **Component resources held by the host** use the same `Handle` as proxies: an
  `Arc<Held>` holding the owner's `ResourceAny` and slot. `Runtime::call` converts with a
  `Conv` that knows the component.
  - **Lifting:** taking a result lifts the component's own resource into a new handle,
    or takes the proxy entry for another component's resource.
  - **Lowering:** passing a handle lowers to the owner's `ResourceAny` in the owner's
    store, or to a proxy anywhere else (temporary for borrows). An `own` takes the handle
    out of the `Held`, leaving it empty.
  - **Drops:** dropping the last `Held` calls `resource_drop` in the owner.
- Host functions convert to and from `crosscomponent::Val`. An error returned by a host
  function, or by a nested component, is carried through the guest's trap as the original
  `Error`, so the outermost caller sees `Error::Host(..)` and not a wrapped trap.
- WASI is `wasmtime_wasi::p2::add_to_linker_sync` with a `WasiCtx` built from `Config`
  (sockets are denied by default; no address passes the default check).
- Fuel is always enabled on the engine; `fuel: None` means `u64::MAX` per call.
- **Timeout:**
  - **Epochs:** epoch interruption is always enabled. A thread per runtime advances the
    engine's epoch every 5 ms (`Ticker`), and each call sets its store's epoch deadline
    in ticks (`arm`). Running past it traps with `Trap::Interrupt`, which maps to
    `Error::Timeout`.
  - **Sleeps:** epochs only interrupt wasm, not a guest blocked in a WASI host call. So
    the linker shadows `wasi:clocks/monotonic-clock`'s `subscribe-duration` and
    `subscribe-instant`. A sleep that would end past the call's deadline traps with
    `Trap::Interrupt` at once; shorter sleeps work as usual. Each store gets its own
    monotonic clock (`Clock`), so `subscribe-instant` can compute the wait.
  - **Version check:** the shadowed instance name pins wasmtime-wasi's interface version
    (`MONOTONIC_CLOCK`). The timeout scenario's sleeping guest fails if that ever stops
    matching.
- **Nested calls** (`Caller`): `call` copies out what it needs (the slot, name, exports
  and `Keys`) under a short shared borrow of the runtime, and doesn't hold it while the
  guest runs. So an async host function's future, run by `block_on` inside the host call,
  can call in again. A component on the stack has its slot locked, so `try_lock` makes a
  call into it `Error::Reentrant`, as for any reentrant call.
- The calls are synchronous inside `async fn`s. wasmtime-wasi drives its own Tokio, so don't
  call from a current-thread Tokio runtime.

## Web

The browser has no component model, so each component is transpiled to JavaScript plus
core modules, as `jco transpile` does, and the browser instantiates those. Reusing jco keeps
its canonical-ABI implementation and semantics instead of writing our own.

- **Transpiling happens inside the host.** `js-component-bindgen`, the Rust crate behind
  jco, compiles to `wasm32-unknown-unknown`. It's called with
  `instantiation_mode: Async` and `base64_cutoff: 0`, so core modules come out as separate
  files. The generated JS is imported from a Blob URL (`web.js`), and core modules are
  compiled from the transpiler's output when the generated code asks for them. The host
  needs no JS tooling or CDN for this step.
  - **Size:** the test harness is 10.2 MB of wasm, 1.8 MB gzipped, and the transpiler is
    most of it: without it (below), 3.2 MB and 0.6 MB.
  - **Fast path:** transpiling uses `perf_sync_fast_path`, which skips per-call task
    bookkeeping in components where nothing can observe it (one instance, no async). It
    halves the generated JS (provider fixture: 308 KB to 140 KB) and the time per call
    (14 µs to 6.5 µs for `add`).
  - **Transpile cache:** the last 32 transpiled components are kept per thread, keyed by
    the SHA-256 of their bytes and the runtime URL. Each entry holds the imported JS module and
    the raw core modules. A repeat load skips transpiling and the JS import, and only
    applies its limits and instantiates: about 4 ms instead of 28 ms for the provider
    fixture. Sharing the module is safe because the generated code keeps all its state
    inside `instantiate`. The `same_component_twice` scenario checks that instances keep
    separate state and traps.
  - **Shared jco runtime (opt-in):** with `set_jco_runtime_url`, generated code imports
    `@bytecodealliance/jco-cm-runtime` (0.0.3, experimental) from that URL instead of
    bundling it (`cm_runtime_es_module`, plus `cm_runtime_sync_imports`).
    - **Smaller output:** the generated JS shrinks to about 79 KB.
    - **Cost:** the first load fetches the runtime's files (about 15 ms more against a
      local server).
    - **When it helps:** with the cache, repeat loads gain nothing more. It pays off only
      when loading many *different* components.

    Off by default.
  - **Persistent cache** (`set_persistent_cache`, on by default). Transpiled output is
    also stored in IndexedDB (`cacheGet`/`cachePut` in `web.js`), so the first load in a
    later page visit skips transpiling and only imports the JS.
    - **What's stored:** the fixed-up JS source, the import keys and the raw core modules.
    - **Key:** the cache format, this crate's version, the component's SHA-256 and the
      runtime URL. The hash is SHA-256 rather than a 64-bit hash because components are
      untrusted and the cache outlives the page.
    - **Size:** the 64 most recently used entries are kept (an index on `used`).
    - **Failures:** any IndexedDB failure (none available, private mode, quota) is a miss
      and a skipped write, never an error.
  - **First load,** for the provider fixture:
    - **First visit:** about 125 ms, mostly the transpiler's cold first run.
    - **Later visits, from IndexedDB:** about 34 ms.
- **The transpiler** lives in the crate `crosscomponent-transpile` (`transpile/`): the
  options above, `jsfix`, and `pretranspile`.
  - **Feature:** the browser backend depends on it through the `transpiler` feature
    (default).
  - **Why a separate crate:** Cargo can't enable a dependency for one target only, so a
    native build tool can depend on the transpiler without native crosscomponent builds
    compiling it. That would cost two more copies of wasmtime-environ, about 35 s on a
    debug build.
- **Pre-transpiled components** (`crosscomponent_transpile::pretranspile`, read by
  `pretranspiled.rs`). Without the `transpiler` feature, a host loads only components
  transpiled ahead of time, and `load` refuses others with `Error::Unsupported`.
  - **Format:** a header (`\0ccj`, not wasm's `\0asm`) and a format version, then the
    generated JS, its import keys, the core modules, and the component's WIT encoded as
    a WIT package (`wit_component::encode`) with the world's name.
  - **Readers:** `load`, `inspect`, `load_all` and `reload` recognise the header, and
    read the WIT from the package instead of the component. So linking, value
    conversion and `allow_imports` work the same.
  - **Natively:** wasmtime needs the component itself, so `load` refuses a pre-transpiled
    one with `Error::Invalid`.
  - **Same code:** `pretranspile` calls the same `transpile` the browser does, so its
    output is what the browser would make.
  - **Caching:** loads are cached in memory by the SHA-256 of the pre-transpiled bytes
    (not anything they claim). They aren't stored in IndexedDB: nothing is transpiled.
  - **Versions:** `crosscomponent_transpile::VERSION` changes with the format, the
    transpile options or `jsfix`. It's also part of the IndexedDB key, and
    `pretranspiled::VERSION` must match it. A loader refuses other versions with a
    message asking for the component to be pre-transpiled again.
  - **jco's runtime:** it's always bundled, since `set_jco_runtime_url` is a runtime
    setting.
- **Types.** The component's WIT is decoded with `wit-parser` 0.259 (the version
  js-component-bindgen uses), so converting between `Val` and JS follows the declared types:
  a JS number becomes a `u32`, `f32` and so on according to the signature.
- **Values** follow jco's conventions:

  | WIT | JS |
  |---|---|
  | u64/s64 | BigInt |
  | records, flags | objects with lowerCamelCase keys (flags map to booleans) |
  | variants | `{tag, val}` with the kebab-case tag |
  | enums | strings |
  | `option<T>` | `T` or `undefined`; `{tag}` if `T` is itself an option |
  | nested `result` | `{tag: "ok"\|"err", val}` |
  | `list<number>` | typed arrays (`list<u8>` is `Val::Bytes` on the Rust side) |
  | function names | lowerCamelCase |

  An exported function that returns a `result` returns the ok payload, or throws a
  `ComponentError` whose `payload` is the err payload. A host import may also return
  `{tag, val}` directly, which is what host functions do.
- **Import keys.** The generated code looks imports up by *unversioned* interface name
  (`test:fixtures/math`), using the list `transpile` returns. Each key is matched to the
  versioned WIT import and resolved as natively:
  - **Host interface:** an object of `variadic` JS functions that wrap Rust closures.
  - **Provider component:** the provider's export object, linked through `linkInterface`
    (below).
- **Linking and resources** (`web.js`). Values between components keep jco's conventions,
  so they mostly pass straight through. Every function is wrapped, though, so a call
  into the provider:
  - goes through `callGuarded`, which refuels the provider and checks its `busy` flag
    (`Error::Reentrant`);
  - translates resources (`express`).

  How resources are translated:
  - A resource object `R` is an instance of the class its owner exports. Owners are
    recorded with `registerClasses`.
  - Any other component sees `R` as a wrapper `W`, created from that component's *link
    class* for R's class. The link class's constructor, methods, statics and dispose call
    through to the provider. A `WeakMap` maps wrappers back to `R`.
  - Wrappers are needed for three reasons. jco's glue keys its capture table by
    `Symbol.for('cabiRep')`, which collides across providers. Every call into the owner
    must be guarded and refuelled. And a component's resources need dropping when it is
    unloaded: the wrappers it received as results are tracked by `WeakRef`, and disposed
    by `disposeOwned`.
  - Dropping a handle in a consumer calls `W[Symbol.dispose]`, which calls
    `R[Symbol.dispose]` in the owner. That's deterministic, with no GC involved.
- **Host resources** (`hostProto`, `hostClass`, `hostInstance` in `web.js`). Each host
  resource type has one JS prototype per runtime, shared by every component, holding its
  methods and `Symbol.dispose`.
  - **Classes:** each component's import gets its own class, whose `Symbol.hasInstance`
    checks the type key. Instances therefore pass jco's `instanceof` checks in any
    component, and move between components untouched.
  - **Instances:** a handle is an object carrying the rep. The value converters map WIT
    handle types to host keys via `Types::handles`, which is built from the host's
    definitions.
  - **Drops:** jco disposes a handle when the guest drops it. Owned instances are also
    registered with a `FinalizationRegistry`, so a component unloaded while holding them
    still releases them, once they're collected. `web-test` checks this with
    `--expose-gc`. An `own` parameter taken by the host unregisters the instance.
- **Component resources held by the host:** `Held` keeps the owner's object `R`.
  - **Results:** `heldResource` unwraps a wrapper a component returned and marks it
    escaped, so `disposeOwned` skips it when that component is unloaded. It also gives
    the type a key, from a range apart from host keys.
  - **Arguments:** `expressFor` turns `R` into what the target component expects, either
    `R` itself or that component's wrapper.
  - **Drops:** the last `Held` going calls `R[Symbol.dispose]` through the owner's guard.
  - **Resource functions:** `invoke` calls them on jco's exported class: `new C(..)`, a
    prototype method with `this`, or a static.
- **Component resources in host functions:** `host_closure` converts with the importing
  component's state, so arguments arrive as wrappers and results leave through
  `expressFor`.
  - **`own`:** `heldResource` marks the wrapper escaped.
  - **`borrow`:** `heldResource` leaves the wrapper alone, and the `Held` is emptied when
    the host function returns.
  - **JS host functions (SDK):** `hostJs` unwraps arguments to the owners' objects, as
    `call_js` returns them. It marks them escaped in the parameters whose type can hold
    an `own` (`escaping_params`), and expresses what the function returns for the
    component.
- **Patching the generated JS** (`transpile/src/jsfix.rs`). When a provider returns a `list` of owned
  resources, jco's glue declares the per-element `var rscN`/`var handleN` inside the
  loop. The dispose closures all capture the last element, so all but one element leaked.
  Those declarations are turned into `let` inside `for` loop bodies, using a small scanner
  that skips strings, templates and comments.
- **Errors.** A host function's error is stored in the runtime's `pending` slot, and a
  marked JS `Error` is thrown to unwind the guest. It isn't a `WebAssembly.RuntimeError`,
  so jco doesn't mark the component trapped. jco's result-import glue rethrows `Error`
  instances, so the error isn't turned into an err value. The outermost caller then returns
  the pending error. `ComponentExit` maps to `Error::Exit`, and anything else to
  `Error::Trap`.
- **Async host functions** (`host_func_async`, or a JS host function with `async`) use
  JSPI (`WebAssembly.Suspending` / `promising`): the guest's stack suspends while the
  function's promise is pending, and the page goes on.
  - **Which components are async:** decided at load, before transpiling, since links are
    fixed then (`async_imports` in `web.rs`). An import is async when it resolves to an
    async host function, or to anything exported by an async component. Its names go to
    js-component-bindgen 2.20's `AsyncMode::JavaScriptPromiseIntegration` as
    `iface#func`, with and without the version (jco matches the component's import name),
    and as bare names at the top level.
  - **Exports:** an async component has *every* export made promise-returning (`"*"`).
    jco works out which exports can actually suspend, but doesn't report it, and a
    consumer must know before it is transpiled. So everything importing from an async
    component is async too.
  - **Cost:** JSPI turns off `perf_sync_fast_path` for that component. Through the JS SDK
    in Chromium, `add` (no host call) went from 12.6 µs to 15.4 µs per call, and `greet`
    (one async host call, which suspends) from 17.8 µs to 54.4 µs. Sync components are
    unaffected.
  - **Cache:** the set of async imports is part of the transpile cache key, in memory and
    in IndexedDB. Pre-transpiled components can't import async functions
    (`Error::Unsupported`), and nor can anything without JSPI.
  - **Calls:** `callGuarded` keeps a component busy until its promise settles. `through`
    passes promises between components, and `call` / `call_js` await them (`settle`). The
    `hosts` table isn't borrowed across that wait.
  - **Timeouts:** `raceDeadline` races each suspending import (an async host function, or
    a call into an async provider) against the *importing* component's deadline. If the
    deadline wins, the call fails with `Error::Timeout`, and the component is marked
    `poisoned`, so later calls are `Error::Trap`. That matches native, where wasmtime
    refuses to enter the instance again. A promise settling late is ignored.
  - **Errors:** jco's suspending wrapper records an error from such an import as a trap,
    so an async host function's error poisons the component, as natively. The error itself
    is still reported through `pending` as `Error::Host`.
- **WASI.** `@bytecodealliance/preview2-shim` 0.32's browser build is loaded with
  `import()` from `set_wasi_shim_url`. The default is a pinned jsDelivr URL, and the tests
  serve a vendored copy. The browser build only uses relative imports, so a plain static
  copy works. `wasiImports` builds each component's imports itself rather than using
  `WASIShim`, so it can sandbox:
  - **cli:** `createCli` with the component's own args, env and stdout/stderr (discard,
    console, or a capture sink);
  - **filesystem:** no preopened directories;
  - **outgoing HTTP:** fails with `access-denied`;
  - **sockets:** the shim's browser sockets are all `not-supported`.

  Clocks and random are the shim's shared ones.
- **Unloading** drops the instance, its closures and its JS objects; the GC frees them.
- **Limits** (`limits.rs`). Browsers can't interrupt wasm or count instructions, so each
  core module is rewritten before it's compiled, using wasmparser and wasm-encoder's
  `Reencode`:
  - **Memory:** each memory the module defines has its maximum lowered to `max_memory`,
    so `memory.grow` past it returns -1, as under wasmtime's limiter. A module whose
    minimum is already over the limit fails to load.
  - **Fuel:** a mutable `i64` global is appended, initialised to the budget and exported as
    `crosscomponent:fuel`. At the start of every straight-line run of instructions the
    run's length is subtracted, and the module hits `unreachable` once the global goes
    negative. A run ends at any block, loop, if/else, branch, call or return, so every
    loop iteration and every call is charged.
  - **Time:** a second counter, `crosscomponent:ticks`, is charged at the same points.
    When it goes negative the module calls an imported `crosscomponent.check()`, which
    resets the counter to a million and returns 1 once `performance.now()` is past the
    call's deadline; the module then hits `unreachable`. The import comes after the
    module's other imported functions, so its own functions move up by one. `Reencode`'s
    `function_index` hook renumbers every call, export, element and start.
  - **Sleeps:** a synchronous guest can't block in a browser. By default its
    `pollable.block()` returns at once, so a sleep ends early instead of holding the page.
    `web.js` replaces the shim's `block` with a check that creates no promise: in
    synchronous bindings nothing can await it, and the shim's own promise rejected
    unhandled once the guest dropped the pollable.
  - **`Config::blocking_sleeps`:** sleeps really wait, with the guest suspended (JSPI).
    - **Async imports:** the component's `wasi:io/poll` `[method]pollable.block` and `poll`
      join its async imports, so it's an async component, with the cost described under
      async host functions.
    - **Tagging:** jco calls `block` on the shim's shared `Pollable` prototype, so it can't
      differ per component. Instead the component gets its own monotonic clock
      (`blockingClock`), whose `subscribe-duration` / `subscribe-instant` tag the pollable
      with the component's state. The patched `block` waits with the shim's own promise
      for tagged pollables, raced against the deadline (`raceDeadline`), and keeps the
      no-op for the rest. `poll` is the shim's, which calls `block`.
    - **Deadlines:** as natively, a sleep that would end past the call's deadline fails
      the call at once with `Error::Timeout`, and poisons the component.
    - **Limits:** only clock pollables are tagged, so waits on streams still return at
      once. Pre-transpiled components can't use it.

  A custom `instantiateCore` collects each module's fuel global and tick counter, and
  supplies its `check`. `callGuarded` refills
  them before every call into the component, including calls from other components, so
  the budget is per call, as natively, and sets the call's deadline. When a trap follows
  a failed `check`, the error is tagged and becomes `Error::Timeout`. When it leaves a fuel
  global negative, it becomes `Error::OutOfFuel`.

  Differences from native:
  - fuel is counted per core module rather than per store;
  - the cost model is "instructions in the run", not wasmtime's exact per-operator count;
  - the rewrite only happens when a limit is set, so unlimited components run unmodified.

## Calls between components in browsers (prototype findings)

Measured with `js/bench` (Chromium, release fixtures). "Linked" is how crosscomponent links
components today; "composed" is the two composed ahead of time into one component, so jco
emits wasmtime's fused adapters (FACT) as core wasm between them.

| Call (consumer -> provider) | Linked | Composed, as jco emits it | + multi-memory | + no sync-call bracketing | + short-string check |
|---|---|---|---|---|---|
| `noop(u32)` | 60 ns | 1.39 µs | 1.6 µs | 39 ns | 31 ns |
| `list<u8>` 4 KiB | 6.2 µs | 85 µs | 4.5 µs | 1.9 µs | 1.75 µs |
| `list<u8>` 64 KiB | 54 µs | 1.31 ms | 30 µs | 24 µs | 27 µs |
| `string` 4 KiB | 11.7 µs | 2.9 µs | 2.9 µs | 0.81 µs | 0.96 µs |
| `list<vertex>` 4 KiB | 91 µs | 21 µs | 2.4 µs | 0.42 µs | 0.46 µs |
| `list<vertex>` 64 KiB | 1.35 ms | 281 µs | 5.8 µs | 5.3 µs | 4.5 µs |
| `list<string>`, 1024 | 941 µs | 502 µs | 458 µs | 451 µs | 257 µs |

- **Linked calls** cost about 60 ns for scalars, but values are converted to JS and back
  (records become objects; strings go through `TextDecoder`/`TextEncoder`).
- **FACT adapters** copy values wasm to wasm. Three things in jco's output get in the way:
  - **Memory:** without jco's `multi_memory` option, the adapter reads the caller's memory
    through a JS call per load (`augments`). With it, it uses both memories directly.
    Browsers without multi-memory can't compile such adapters.
  - **Bracketing:** each adapter calls `enter-sync-call` / `exit-sync-call` (jco JS
    trampolines, about 1.5 µs a call). wasmtime omits them for "thread transparent"
    adapters, but a callee that imports anything from the host (every Rust component
    imports WASI) isn't. crosscomponent has no component-model threads or async between
    components, so the pair has nothing to save; the column turns them into no-ops.
  - **Strings:** each string copy calls a JS transcoder that validates UTF-8 by decoding
    with `TextDecoder`. The last column checks strings of 64 bytes or fewer in a loop
    instead. Doing it in wasm (our `instantiateCore` could supply wasm transcoders) would
    remove the JS call per string.
- **Composition** makes the pair one component, so they lose separate unload, reload and
  limits (a link group). Linking separately loaded components through FACT would need the
  adapter generated per link, outside jco.

## JavaScript SDK (`js/`)

- **Layers:** `src/lib.rs` (wasm-bindgen exports `RawRuntime`, `RawResourceType`,
  `inspect`, the `set*` functions) and `index.js` / `index.d.ts`, the public API.
  `index.js` initialises the wasm module on first use, accepts `ArrayBuffer`,
  `Uint8Array` or `Response`, and wraps the raw classes.
- **Values skip `Val`.** The core has browser-only entry points for the SDK:
  - `host_func_js`: the import *is* the host's JS function, wrapped by `hostJs` so a
    throw becomes a host error, and owned host handles passed in are released (the host
    owns them now, as in the Rust path).
    `hostFunc`'s options map to `host_func_js_opts`: `withCaller` puts the caller's id
    first, and `async` makes it an async host function (see Web).
  - `host_resource_js`: the drop callback is a JS function.
  - `call_js`: jco values in and out. Arguments are checked against the WIT types first
    (`from_js` in check-only mode), because jco would coerce `"x"` to `0` for a `u32`.
    Component resources pass through `expressArgs` / `canonicalDeep`, and a `result`
    comes back as `{tag, val}`, so throwing always means the call itself failed.
  - `js_handles`: makes host handles from JS.
- **Concurrency:** the runtime is behind an `async_lock::Mutex`, because JS can start an
  operation while another runs.
  - **Asynchronous methods** return promises (`future_to_promise`) that wait their turn.
  - **Synchronous methods** use `try_lock` and throw `kind: "Busy"` rather than block.
  - **Calls during a suspended call:** JS only runs during a call if that call is suspended
    in an async host function. So when a call holds the lock (`calling`), another `call`
    goes in at once through the runtime's `Caller` instead of waiting, which would
    deadlock a host function that calls the runtime. It is reentrancy-checked as usual.
- **Errors:** JS `Error`s whose `kind` is the `Error` variant's name, plus its fields
  (`component`, `import`, `dependents`, …).
- **Package:** 1.8 MB packed (9.8 MB wasm). `npm pack` ships `index.js`, `index.d.ts`,
  `dist/` and the README. `index.d.ts` is type-checked against a usage file with
  `tsc --strict`.
- **Tests:** `test/tests.js` drives the public API in Chromium (`node test/run.mjs`):
  - values and host functions;
  - linking, batches and reload;
  - errors (including `Busy`);
  - host resources, checked for no double drops after a forced GC;
  - component resources;
  - WASI and top-level functions;
  - `inspect`.

## Typed bindings

`bindgen!` (crate `crosscomponent-macro`, feature `bindgen`, on by default) reads a WIT world
at compile time with wit-parser. It generates plain Rust over the `Val` API, so the same
code works on every backend and nothing backend-specific is generated.

- **Modules:** every interface of the world becomes a module `ns::package::interface`
  with a `NAME` constant. WASI imports are skipped, since the runtime provides them.
- **Types:** they implement `typed::IntoVal` / `typed::FromVal`.

  | WIT | Rust |
  |---|---|
  | records | structs |
  | variants, enums | enums |
  | flags | structs of `bool`s |
  | `list`, `option`, `result`, `tuple` | `Vec`, `Option`, `Result`, tuples |
  | resources | handle structs wrapping `typed::Handle` |

  Names follow Rust conventions, and keywords get a trailing `_`.
- **Imported interfaces** get a `Host` trait (`&self` methods returning
  `Result<T, String>`, `Send + Sync + 'static`) and `add_to_runtime(rt, Arc<impl Host>)`.
  That registers each function with `host_func` and each resource with `host_resource`;
  the resource's `*_drop` trait method is its drop callback. Resource functions become
  `entity_new`, `entity_move_by(&self, this: &Entity, ..)` and `entity_spawn`. A
  top-level `borrow` parameter is `&Handle`.
- **Handles:** a handle struct wraps a `typed::Handle`, which is either the host's `rep`
  (`Entity::new(rep)`, `e.rep()`) or a held component resource.
- **Exported interfaces** get `Exports { id }` with an `async` method per function, which
  converts the arguments, calls `Runtime::call` and converts the result. That includes
  resource functions: `counter_new`, `counter_get(rt, &counter)`, `counter_merge`.
  Functions exported at the world level go in a root `Exports`.
- **Handles and resource types:** converting a handle into a `Val` needs its
  `ResourceType`, which only exists once `host_resource` has run. So conversions take a
  `typed::Cx` (`Runtime::typed_cx`) that looks resource types up by interface and name in
  the runtime's shared table, including types defined later.
- **Rebuilds:** `include_str!` of every WIT file makes Cargo rebuild when the WIT changes.
- **Limits:**
  - A record field of type `borrow<T>` becomes an owned handle.
  - Async functions are skipped.
  - Generated paths use `::crosscomponent`, so the crate must be a direct dependency
    under that name.

## Tests

`tests/scenarios/mod.rs` holds one suite of scenarios that return `Err(message)` instead of
panicking. `tests/native.rs` runs it with `cargo test`. `web-test/` runs it in headless
Chromium:

```
web-test/build.sh
node web-test/run.mjs
```

`build.sh` builds the fixtures and pre-transpiles them, builds the harness twice (with the
transpiler into `pkg/`, without it into `pkg-lean/`), runs wasm-bindgen 0.2.130, and vendors the shim and jco's
runtime. Every scenario runs on both backends, `typed_bindings` included.
`run.mjs --lean` runs the lean build on the pre-transpiled fixtures (every scenario,
plus a check that plain components are refused). The full build also links a
pre-transpiled provider to a consumer it transpiles.
`transpile/tests` checks natively that each fixture pre-transpiles, with the same
`inspect` result as the component.
`run.mjs --runtime` runs them with the shared jco runtime, and `run.mjs --bench` times
loads and calls instead. `run.mjs --reload` runs the page twice in one browser profile, the
second time with a warm IndexedDB cache. A browser-only check (`persistent_transpile_cache`)
covers both paths: a load served from IndexedDB once memory is cleared, and transpiling
again with the cache off. `web-test` adds a browser-only
check that unloaded host handles are collected (Chromium with `--expose-gc`).
`tests/bindgen.rs` compiles bindings for a WIT file with every supported type
(`tests/wit/kitchen.wit`) and checks their conversions.

## Worker isolation

Implemented as library primitives plus a recipe (`js/examples/worker-groups`). The goal: wall-clock timeouts that can stop any guest, and pages that
stay responsive while components run. In browsers that needs workers, because only
`worker.terminate()` stops a guest the tick check can't reach.

**Approach: primitives in the library, orchestration in the consumer.** A *group* is just a
`Runtime` in a dedicated worker. The SDK already uses only what a module worker has
(`import()` of Blob URLs, IndexedDB, `performance.now`). Placement, transport, termination,
restarts, linking across workers and concurrency are left to the consumer, shown by a recipe.
The library adds only what needs its internals: transpiling with JSPI and suspending guests.

JSPI (`WebAssembly.Suspending` / `WebAssembly.promising`) is Baseline 2026: Chrome and Edge
137, Firefox 153, Safari 27, Node.js 25. On an engine without it, loading a component that
needs it fails with `Error::Unsupported`. Components that don't need it are unaffected.

### Primitives

1. **Async host functions** (done). `host_func_async(iface, name, |caller, args| async {..})`
   in Rust; `hostFunc(iface, name, fn, { async: true })` in the JS SDK. In browsers the
   guest suspends (JSPI) while the page goes on; natively the future runs to completion on
   the calling thread, in a small `block_on` that gives up at the call's deadline. A
   timeout during the wait poisons the component on both backends. The browser details
   (which components become async, cost, cache key, timeouts) are under Web.
2. **Nested calls during suspension** (done). While a call is suspended in an async host
   function, the same runtime accepts other calls. Without this, forwarding deadlocks: A in
   runtime 1 calls B in runtime 2, which calls C back in runtime 1. The `nested_calls`
   scenario runs exactly that chain on both backends.
   - **API:** `rt.caller()` returns a `Caller`, which is just the runtime's key: `Copy`,
     `Send` and `Sync`, so `Send + Sync` host functions can capture it. `caller.call(..)`
     finds the runtime in a thread-local registry, on the thread host functions run on.
     `Runtime::call` keeps `&mut self`.
   - **Borrows:** the backend sits in an `Rc<RefCell<..>>`. Both backends' `call` take only
     short shared borrows, not while the guest runs or awaits. `load` keeps its borrow on
     purpose, so a call in during a load is `Error::Reentrant`, not a panic. A `Caller`
     whose runtime is gone gets `Error::Unsupported`.
   - **Reentrancy:** a call into a component on the suspended stack is `Error::Reentrant`;
     other components run normally.
   - **JS SDK:** a `call` while a call holds the lock goes in through the `Caller` (see
     JavaScript SDK). So a JS async host function can call the runtime, and other calls
     the page makes during a suspension run too.
   - **Out of scope:** overlapping top-level calls from Rust. Those stay serial.
3. **Interface signatures** (done). `ComponentInfo::functions` (JS `info.functions`) lists the
   functions of each imported and exported interface by full name, with WIT names
   (`[method]counter.get` included). Names are all forwarding needs, since `Val`s (and
   jco values) pass through unchanged, so parameter types weren't added.
   `rt.forward_interface(iface, &funcs, |caller, func, args| async {..})` (JS
   `rt.forwardInterface(iface, funcs, (func, args, caller) => ..)`) registers an async host
   function per function. Resources don't cross runtimes this way.
4. **Real sleeps** (done). `Config::blocking_sleeps` (JS `blockingSleeps`) makes
   `wasi:io/poll`'s `block` / `poll` suspending imports, so clock sleeps wait while the page
   goes on. A sleep past the deadline fails at once, as natively. It's off by default,
   keeping the early return. Natively it does nothing, because sleeps always wait there.
   Details under Web, Limits.
5. **The caller's identity** (done). `host_func_with_caller` gives the host function the
   calling `ComponentId` before its arguments, for routing, call chains and permissions.
   The JS SDK's `hostFunc(iface, name, fn, { withCaller: true })` passes the id as a
   number first (`host_func_js_with_caller`). The id is known before instantiation on both
   backends, so calls made while a component starts up see it too, and `reload` keeps it.
   `host_func` is `host_func_with_caller` ignoring the id. Typed bindings don't expose it
   yet.
6. **The SDK in workers** (done). It needed no changes: it uses only what a module worker
   has.
   - **Sharing the module:** `initialize()` accepts a `WebAssembly.Module` (wasm-bindgen
     takes one), so the page compiles the SDK once and posts it to each worker. The recipe's
     `sdkModule()` does this.
   - **Cache:** the IndexedDB transpile cache is already shared, since it's per origin.
   - **Pre-transpiled components:** workers can use the build without the `transpiler`
     feature and load components pre-transpiled with `crosscomponent-transpile`, so they
     don't carry the transpiler at all.
   - **Tests:** the SDK test `worker groups` runs the SDK in module workers, through the
     recipe.

### Left to the consumer

| Concern | How, with which primitive |
|---|---|
| **Placement** (one runtime, one per component, groups) | a `Runtime` per worker (6) |
| **Transport** | JSPI over `postMessage` (1). A SharedArrayBuffer + `Atomics.wait` transport already works with sync host functions, if the page is cross-origin isolated (COOP/COEP). |
| **Hub vs direct `MessagePort`s** | their choice (1, 2) |
| **Values** | jco values through `call_js` / `host_func_js`; they structured-clone as they are |
| **Host resources** | `host_resource` on the receiving side, with the consumer's token as `rep` |
| **Component resources** | a `host_resource` proxy on the consumer's side, `Held` objects in a table on the owner's side (3) |
| **Running guests past the deadline** | a watchdog and `worker.terminate()`. The in-guest tick check still runs inside the worker. |
| **Poisoning and restart** | a terminated worker takes its runtime with it. Restarting means a new worker, loading the bytes again and re-forwarding. |
| **Linking across workers** | forwarding host functions (1–3). Host interfaces already take priority over components. |
| **Reentrancy across runtimes** | the chain (component ids) carried in the consumer's messages (5) |
| **Concurrency** | One chain at a time per cluster of linked runtimes, one lock each: deterministic and easy. A wait-for graph gives more parallelism but fails nondeterministically; documented as such and not recommended. |

**What forwarding can't express:** what rule 13 rules out anyway. Proxies cover resources
the *provider* owns, and component resources as host function parameters and results (rule
12) let a forwarder hold them on the owner's side.

### Plan

1. ✅ Async host functions, `blocking_sleeps`, caller identity (1, 4, 5): the JSPI transpile
   mode and timeouts while suspended.
2. ✅ Nested calls during suspension (2).
3. ✅ Signatures and `forwardInterface` (3), the SDK in workers (6), and the recipe
   `js/examples/worker-groups`: a group per worker, a watchdog, restarts and forwarding
   between groups through a main-thread hub. The recipe doubles as the test: a chain
   from group a to group b, through the page and back into a; an endless loop stopped by
   the watchdog; a restart with the same ids.

If consumers all end up copying the recipe, it can become an optional module later without
changing the core.

## Releasing

Four packages, published in this order (each depends on the ones before):

1. `crosscomponent-macro` (`macro/`)
2. `crosscomponent-transpile` (`transpile/`)
3. `crosscomponent`. Check all three first with
   `cargo package -p crosscomponent-macro -p crosscomponent-transpile -p crosscomponent`,
   which builds each from its packaged form against the others.
4. The npm package `crosscomponent`: `js/build.sh`, then `npm publish` in `js/`.
   `npm pack --dry-run` lists what ships.

Versions move together. A change to the transpiled output also needs
`crosscomponent_transpile::VERSION` bumped (with `pretranspiled::VERSION`). The CI workflow
runs clippy and rustdoc with warnings denied, the native tests, and the browser suites.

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
2. ✅ Web backend (jco transpiler in-process + preview2-shim), same scenarios in Chromium.
   Transpiling uses the fast path, results are cached in memory and in IndexedDB, and a
   shared jco runtime is opt-in. Hosts that ship components pre-transpiled
   (`crosscomponent-transpile`) can leave the transpiler out (feature `transpiler`).
3. ✅ Resources across components (proxies natively, wrappers in browsers), resources
   defined by the host, and component-defined resources held by the host as `Val`s.
   Component resources also work as host function parameters and results.
4. ✅ Typed bindings (`bindgen!`), resource functions included.
5. ✅ Browser limits (metering and memory rewriting). ✅ Async host functions (JSPI) and
   host functions told their caller, `blocking_sleeps`, and nested calls during
   suspension (`Runtime::caller`). Wall-clock timeouts that stop any guest are a
   documented pattern: runtimes in workers (`js/examples/worker-groups`, see Worker
   isolation).
6. ✅ JS SDK (npm package `crosscomponent`, `js/`), including `forwardInterface`, the SDK in
   workers, and the `worker-groups` recipe (see Worker isolation). Next: publishing.
7. ✅ Release prep: crates.io and npm metadata, packaging verified, CI
   (`.github/workflows/crosscomponent.yml`). See "Releasing".
8. Component-model async / WASI 0.3.
