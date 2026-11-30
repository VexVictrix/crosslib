# CrossComponent
Load WebAssembly components and link them to each other at runtime, with one API on native
platforms and WebAssembly. Components are sandboxed: they get nothing unless you grant it.

```rust
use crosscomponent::{Config, Output, Runtime, Val};

let mut rt = Runtime::new(Config { stdout: Output::Inherit, fuel: Some(100_000_000), ..Config::default() })?;

// Interfaces your program offers to components.
rt.host_func("game:api/log@1.0.0", "log", |args| {
	println!("mod says {}", args[0].as_str().unwrap_or_default());
	Ok(vec![])
})?;

// Resource types your program defines: handles carry your own id (`rep`).
let entity = rt.host_resource("game:api/world@1.0.0", "entity", |rep| despawn(rep))?;
rt.host_func("game:api/world@1.0.0", "[constructor]entity", move |args| {
	Ok(vec![entity.own(spawn(args[0].as_str().unwrap_or_default()))])
})?;
rt.host_func("game:api/world@1.0.0", "[method]entity.position", move |args| {
	let id = args[0].as_resource(entity).ok_or("not an entity")?;
	Ok(vec![Val::F32(position(id))])
})?;

// Resources a component defines are `Val::Resource`s too: a host function can take
// them (when its interface `use`s the component's type), keep them and give them back.

let core = rt.load("core", &core_bytes).await?;     // exports game:mod/math
let mod_ = rt.load("mod", &mod_bytes).await?;       // imports game:mod/math from `core`
let out = rt.call(mod_, "game:mod/plugin", "on-tick", &[Val::F32(0.016)]).await?;

let cli = rt.load("tool", &wasi_cli_bytes).await?;  // any WASI 0.2 command
rt.run(cli).await?;

rt.unload_with_dependents(core)?;                   // removes `mod` too
```

Or generate typed bindings from the WIT and skip `Val` entirely:

```rust
crosscomponent::bindgen!({ path: "wit", world: "mod" });
use game::api::{entities, plugin};

impl entities::Host for MyGame {                     // the interfaces you provide
	fn entity_new(&self, name: String) -> Result<entities::Entity, String> { ... }
	fn entity_drop(&self, e: entities::Entity) { ... }  // a component dropped its handle
}
entities::add_to_runtime(&mut rt, Arc::new(my_game))?;

let id = rt.load("mod", &mod_bytes).await?;
plugin::Exports::from(id).on_tick(&mut rt, 0.016).await?;  // the interfaces it exports
```

Natively this runs on wasmtime. In the browser, components are transpiled in-process with
jco's Rust core and WASI comes from `@bytecodealliance/preview2-shim` (point
`crosscomponent::set_wasi_shim_url` at a self-hosted copy for offline use). Loading the
same component again reuses its compiled (natively) or transpiled (browser) form; in
browsers the transpiled form is also kept in IndexedDB for later visits. To ship a smaller
browser build, pre-transpile components ahead of time with the `crosscomponent-pretranspile`
crate (`pretranspile/`; library or CLI) and build crosscomponent without its `transpiler`
feature: about a third of the size. Fuel and memory
limits work on both: natively via wasmtime, in browsers by rewriting each component's core
modules before they're compiled. See [DESIGN.md](DESIGN.md) for the linking rules, the
sandbox and what isn't supported yet.

For JavaScript without a Rust host, `js/` is the npm package `crosscomponent`: the same engine
with a JS API (see [js/README.md](js/README.md)).

Tests build the guest components in `fixtures/` and need `rustup target add wasm32-wasip2`.
`cargo test` runs them natively; `web-test/build.sh && node web-test/run.mjs` runs the same
scenarios in headless Chromium.
