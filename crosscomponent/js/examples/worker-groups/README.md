# Worker groups

A recipe, not part of the package: run groups of components each in their own worker, so a
guest that never returns can be stopped by terminating its worker, and the page stays
responsive while components run. Copy `groups.js` and `worker.js` and adapt them.

```js
import { inspect } from "crosscomponent";
import { Group } from "./groups.js";

const physics = await Group.create("physics", { watchdog: 500 });
await physics.provide("game:api/log", ["log"], (func, [msg]) => console.log(msg));
const engine = await physics.load("engine", engineBytes, { timeout: 200 });

const mods = await Group.create("mods", { watchdog: 500 });
const funcs = (await inspect(engineBytes)).functions["game:api/physics@1.0.0"];
await mods.provide("game:api/physics", funcs, (func, args) => physics.call(engine, "game:api/physics", func, args));
const mod = await mods.load("mod", modBytes, { timeout: 200 });

try {
	await mods.call(mod, "game:mod/plugin", "on-tick", [0.016]);
} catch (e) {
	if (mods.dead) await mods.restart(); // terminated by the watchdog: state starts over
}
```

## How it works

- **A group is a `Runtime` in a module worker** (`worker.js`). The page posts it
  operations (`load`, `call`, ...) and gets results back.
- **The page is the hub.** `group.provide(iface, funcs, fn)` makes each function of `iface` an
  async host function in the worker (`Runtime.forwardInterface`), which asks the page; the
  page answers with `fn(func, args, caller)`. A host function on the page and a link to
  another group are the same thing: `fn` can return another group's `call`.
- **Chains back into a group work.** While a call waits on the page, the worker's runtime
  accepts more calls (the SDK's nested calls), so A → B → A on another component is fine.
  A call into a component that is itself waiting fails with `"Reentrant"`.
- **Timeouts have two layers.** The components' own `Config.timeout` stops loops and long
  waits inside the worker and poisons just that component. The group's `watchdog` (make it
  longer) is the backstop: a call that outlives it terminates the worker, fails with
  `"Timeout"`, and marks the group `dead`.
- **Restarting** starts a new worker and replays the group's `provide`s and `load`s in order,
  so components keep their ids and their state starts over.
- **The SDK's wasm is compiled once** (`sdkModule()`) and posted to each worker; the
  transpile cache in IndexedDB is shared by the whole origin.

## Limits

- **Values only.** Arguments and results cross by structured clone, so records, variants,
  lists, strings and numbers work, but resource handles don't: a resource lives in one
  runtime. An interface with resources needs your own handle table on the page.
- **Every forwarded call is a round trip** through the page (two messages each way between
  groups), so keep cross-group interfaces coarse.
- **One call at a time per page operation chain**: calls from the page into different groups
  run in parallel, but nothing here orders them; if linked groups are called concurrently,
  serialise calls per set of linked groups (see DESIGN.md, Worker isolation).
- Components in a group that import a provided interface are async (JSPI), with slower calls.
