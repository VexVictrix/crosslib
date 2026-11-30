# crosscomponent (JavaScript)
Load WebAssembly components in the browser and link them to each other at runtime. Components
are sandboxed: they get nothing unless you grant it, and fuel, memory and time limits stop
runaway ones. The same engine as the Rust crate, compiled to wasm.

```js
import { Runtime } from "crosscomponent";

const rt = await Runtime.create({ stdout: "inherit", fuel: 100_000_000, timeout: 1000 });

// Interfaces your page offers to components.
rt.hostFunc("game:api/log@1.0.0", "log", (msg) => console.log("mod says", msg));

// Resource types your page defines: handles carry your own id (`rep`).
const entities = new Map();
const entity = rt.hostResource("game:api/world@1.0.0", "entity", (rep) => entities.delete(rep));
rt.hostFunc("game:api/world@1.0.0", "[constructor]entity", (name) => {
	const rep = entities.size + 1;
	entities.set(rep, { name, x: 0 });
	return entity.own(rep);
});
rt.hostFunc("game:api/world@1.0.0", "[method]entity.move-by", (self, dx) => (entities.get(entity.repOf(self)).x += dx));

const core = await rt.load("core", await fetch("core.wasm"));   // exports game:mod/math
const mod = await rt.load("mod", await fetch("mod.wasm"));      // imports it from `core`
await rt.call(mod, "game:mod/plugin", "on-tick", [0.016]);

rt.unloadWithDependents(core);                                  // removes `mod` too
```

**Values** follow [jco](https://github.com/bytecodealliance/jco)'s conventions:

| WIT | JavaScript |
|---|---|
| numbers | numbers (`bigint` for 64-bit integers) |
| records | objects with camelCase fields |
| variants | `{ tag, val }` |
| enums | strings |
| flags | objects of booleans |
| options | `T \| undefined` |
| lists of numbers | typed arrays |
| `result` (returned by a call) | `{ tag: "ok" \| "err", val }` |

Arguments are checked against the function's types. Failures throw an `Error` with a
`kind`: `"Timeout"`, `"OutOfFuel"`, `"Denied"`, `"UnresolvedImport"`, `"Host"`, and so on.

- **`Config`** (for `Runtime.create`, or per component in `load`):
  - `args`, `env`;
  - `stdout` / `stderr`: `"discard"`, `"inherit"` or `"capture"`;
  - `fuel`, `maxMemory`, and `timeout` (milliseconds, per call);
  - `allowImports`: patterns such as `"wasi:cli/*"` or `"game:api/world"`;
  - `blockingSleeps`: WASI sleeps really wait, the component suspended (JSPI) while your
    page goes on. Off by default (sleeps return at once); it makes calls slower.
- **Host functions:** `rt.hostFunc(iface, name, fn, options)`.
  - `{ withCaller: true }` passes the calling component's id first.
  - `{ async: true }`: `fn` may return a promise, and the component waits for it,
    suspended (JSPI), while your page goes on. The component's `timeout` covers the wait;
    running out, or `fn` rejecting, leaves the component usable only for unloading.
    Components that import an async function, and those importing from them, make slower
    calls; pre-transpiled components can't import one.
- **Linking:** each import comes from the host, or from the most recently loaded component
  exporting it. Choose a different one with `rt.setProvider(iface, name)`.
  - `rt.loadAll([...])` loads a batch in dependency order.
  - `rt.reload(id, bytes)` swaps a component and re-links what depends on it.
  - `inspect(bytes)` lists a component's imports and exports without loading it.
- **Resources:**
  - **Defined by your page:** handles are made with `ResourceType.own(rep)`, and read with
    `repOf(handle)`.
  - **Defined by components:** you get the component's objects, from `call` and as
    arguments of host functions. Pass them back to any component (or return them from a
    host function), or release them with `obj[Symbol.dispose]()`. A borrowed one passed
    to a host function is only valid during that call.
- **WASI** comes from `@bytecodealliance/preview2-shim` 0.32, loaded from jsDelivr by default.
  Point `setWasiShimUrl(url)` at a self-hosted copy of its `dist/browser/index.js` for
  offline use or a strict CSP.
- **Caching:** transpiled components are cached in memory and in IndexedDB
  (`setPersistentCache(false)` turns that off).
- **Pre-transpiled components** (made with the `crosscomponent-transpile` crate) load
  like components, without transpiling in the page.
- **Forwarding:** `rt.forwardInterface(iface, funcs, (func, args, caller) => ...)` provides
  an interface by passing its calls on, typically to a component in another runtime or
  worker; `inspect(bytes).functions[iface]` lists the function names.
- **Workers:** the SDK runs in module workers. `initialize(module)` takes a
  `WebAssembly.Module` compiled once on the page. `examples/worker-groups` is a recipe for
  groups of components in workers, with a watchdog that terminates a stuck worker.
- **Concurrency:** operations run one at a time. A synchronous method called while one is
  running throws `"Busy"`. The exception: while a call waits in an async host function,
  other calls go in at once, so an async host function can itself call the runtime. A
  call into a component that is waiting fails with `"Reentrant"`.

## Building and testing

```sh
./build.sh          # cargo + wasm-bindgen 0.2.130 into dist/, fixtures, vendored WASI shim
node test/run.mjs   # the tests in test/tests.js, in headless Chromium (Playwright)
```
