//! Scenarios shared by the native tests (tests/native.rs) and the browser tests (web-test/).
//! Each returns `Err(message)` instead of panicking, so one failure doesn't abort a browser run.

use crosscomponent::{Config, Error, Output, ResourceType, Runtime, Val, inspect};
use std::sync::{Arc, Mutex};
use std::collections::HashMap;

/// Fixture name -> component bytes (see fixtures/).
pub type Fixtures = HashMap<&'static str, Vec<u8>>;
pub const FIXTURES: &[&str] = &["hello", "provider", "consumer", "spin", "hog", "counter_provider", "counter_user", "counter_relay", "relay_user", "host_mod", "host_mod_user", "toplevel", "sleeper", "registry_user", "bytes"];

macro_rules! ensure {
	($cond:expr, $($msg:tt)+) => {
		if !$cond {
			return Err(format!("{}:{}: {}", file!(), line!(), format!($($msg)+)));
		}
	};
}

macro_rules! ok {
	($e:expr) => {
		$e.map_err(|e| format!("{}:{}: {}", file!(), line!(), e))?
	};
}

pub type Result = std::result::Result<(), String>;

/// Typed bindings for a fixture world. `path` is relative to the crate's Cargo.toml, which
/// is `crosscomponent/` for the native tests and `crosscomponent/web-test/` in browsers.
macro_rules! fixture_bindings {
	($module:ident, $world:tt) => {
		#[cfg(not(target_family = "wasm"))]
		mod $module {
			crosscomponent::bindgen!({ path: "fixtures/wit", world: $world });
		}
		#[cfg(target_family = "wasm")]
		mod $module {
			crosscomponent::bindgen!({ path: "../fixtures/wit", world: $world });
		}
	};
}

fixture_bindings!(provider_world, "provider");
fixture_bindings!(host_mod_world, "host-mod");
fixture_bindings!(counter_world, "counter-provider");
fixture_bindings!(toplevel_world, "toplevel");
fixture_bindings!(registry_world, "registry-user");
fixture_bindings!(bytes_world, "bytes");

fn capture() -> Config {
	Config { stdout: Output::Capture, stderr: Output::Capture, ..Config::default() }
}

fn runtime(log: bool) -> Runtime {
	let mut rt = Runtime::new(capture()).unwrap();
	if log {
		rt.host_func("test:fixtures/log@0.1.0", "log", |args| match args {
			[Val::String(s)] if s.starts_with("greeting") => Ok(vec![]),
			other => Err(format!("unexpected log args {other:?}")),
		})
		.unwrap();
	}
	rt
}

pub async fn wasi_command(f: &Fixtures) -> Result {
	let mut rt = Runtime::new(Config {
		args: vec!["hello".into(), "a".into(), "b".into()],
		env: vec![("GREETING".into(), "hi".into())],
		..capture()
	})
	.unwrap();
	let id = ok!(rt.load("hello", &f["hello"]).await);
	ok!(rt.run(id).await);
	let (out, err) = (ok!(rt.stdout(id)), ok!(rt.stderr(id)));
	ensure!(out == "hello from wasi: a b\n", "stdout {out:?}");
	ensure!(err == "GREETING=hi\n", "stderr {err:?}");
	Ok(())
}

pub async fn host_interface_and_values(f: &Fixtures) -> Result {
	let mut rt = runtime(true);
	let p = ok!(rt.load("provider", &f["provider"]).await);
	let exports = ok!(rt.exports(p));
	ensure!(exports.len() == 1 && exports[0].to_string() == "test:fixtures/math@0.1.0", "exports {exports:?}");

	let math = "test:fixtures/math";
	let r = ok!(rt.call(p, math, "add", &[1u32.into(), 2u32.into()]).await);
	ensure!(r == [Val::U32(3)], "add {r:?}");
	let r = ok!(rt.call(p, math, "greet", &["rust".into()]).await);
	ensure!(r == [Val::from("hello, rust!")], "greet {r:?}");
	let point = Val::Record(vec![("x".into(), Val::S32(1)), ("y".into(), Val::S32(5))]);
	let r = ok!(rt.call(p, math, "translate", &[point, Val::S32(10)]).await);
	ensure!(r[0] == Val::Record(vec![("x".into(), Val::S32(11)), ("y".into(), Val::S32(5))]), "translate {r:?}");
	let r = ok!(rt.call(p, math, "area", &[Val::Variant("circle".into(), Some(Box::new(Val::U32(2))))]).await);
	ensure!(r == [Val::Result(Ok(Some(Box::new(Val::U64(12)))))], "area circle {r:?}");
	let r = ok!(rt.call(p, math, "area", &[Val::Variant("empty".into(), None)]).await);
	ensure!(r == [Val::Result(Err(Some(Box::new("empty shape".into()))))], "area empty {r:?}");
	Ok(())
}

pub async fn components_link_and_unload(f: &Fixtures) -> Result {
	let mut rt = runtime(true);
	let p = ok!(rt.load("provider", &f["provider"]).await);
	let c = ok!(rt.load("consumer", &f["consumer"]).await);
	ensure!(ok!(rt.dependencies(c)) == [p], "dependencies");

	let out = ok!(rt.call(c, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("42 hello, consumer! (6, 3) Ok(18) Err(\"empty shape\")")], "run {out:?}");

	ensure!(matches!(rt.unload(p), Err(Error::InUse { .. })), "unload while in use");
	ensure!(ok!(rt.unload_with_dependents(p)) == [c, p], "unload order");
	ensure!(rt.components().is_empty(), "components left");
	Ok(())
}

pub async fn unresolved_import(f: &Fixtures) -> Result {
	let mut rt = runtime(false);
	let err = rt.load("consumer", &f["consumer"]).await.err();
	ensure!(matches!(err, Some(Error::UnresolvedImport { .. })), "consumer alone: {err:?}");
	let err = rt.load("provider", &f["provider"]).await.err();
	ensure!(matches!(err, Some(Error::UnresolvedImport { .. })), "provider without log: {err:?}");
	Ok(())
}

pub async fn host_errors_propagate(f: &Fixtures) -> Result {
	let mut rt = Runtime::new(capture()).unwrap();
	rt.host_func("test:fixtures/log", "log", |_| Err("no logging".into())).unwrap();
	ok!(rt.load("provider", &f["provider"]).await);
	let c = ok!(rt.load("consumer", &f["consumer"]).await);
	let err = rt.call(c, "test:fixtures/app", "run", &[]).await.err();
	ensure!(matches!(&err, Some(Error::Host(m)) if m == "no logging"), "{err:?}");
	Ok(())
}

pub async fn wrong_argument_types(f: &Fixtures) -> Result {
	let mut rt = runtime(true);
	let p = ok!(rt.load("provider", &f["provider"]).await);
	let math = "test:fixtures/math";
	let err = rt.call(p, math, "add", &["x".into()]).await.err();
	ensure!(matches!(err, Some(Error::Type(_))), "arity: {err:?}");
	let err = rt.call(p, math, "add", &["x".into(), 1u32.into()]).await.err();
	ensure!(matches!(err, Some(Error::Type(_))), "type: {err:?}");
	let err = rt.call(p, math, "nope", &[]).await.err();
	ensure!(matches!(err, Some(Error::NoSuchExport(_))), "missing: {err:?}");
	Ok(())
}

pub async fn fuel_stops_runaway_guest(f: &Fixtures) -> Result {
	let mut rt = Runtime::new(Config { fuel: Some(10_000_000), ..Config::default() }).unwrap();
	let id = ok!(rt.load("spin", &f["spin"]).await);
	let err = rt.call(id, "test:fixtures/app", "run", &[]).await.err();
	ensure!(matches!(err, Some(Error::OutOfFuel)), "{err:?}");

	// Fuel is per call: a component under a budget keeps working across many calls.
	let mut rt = runtime(true);
	let budget = Config { fuel: Some(2_000_000), ..capture() };
	ok!(rt.load_with("provider", &f["provider"], budget.clone()).await);
	let c = ok!(rt.load_with("consumer", &f["consumer"], budget).await);
	for _ in 0..20 {
		ok!(rt.call(c, "test:fixtures/app", "run", &[]).await);
	}
	Ok(())
}

pub async fn memory_limit(f: &Fixtures) -> Result {
	let mut rt = Runtime::new(Config { max_memory: Some(16 << 20), ..Config::default() }).unwrap();
	let id = ok!(rt.load("hog", &f["hog"]).await);
	let r = rt.call(id, "test:fixtures/app", "run", &[]).await;
	ensure!(matches!(r, Err(Error::Trap(_))), "{r:?}");
	Ok(())
}

pub async fn resources_between_components(f: &Fixtures) -> Result {
	let mut rt = runtime(false);
	let p = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	let u = ok!(rt.load("counter-user", &f["counter_user"]).await);

	// Constructors, methods, statics, borrows, an own handed back to the owner, resources
	// inside a tuple/list/option, and drops.
	let out = ok!(rt.call(u, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("a=2 alive=3 consumed=12 split=12 after=0")], "run {out:?}");
	ensure!(live_count(&mut rt, p).await? == 0, "leaked counters");

	// Resources a component still holds are dropped in their owner when it is unloaded.
	ok!(rt.call(u, "test:fixtures/holder", "hold", &[Val::U32(3)]).await);
	ensure!(live_count(&mut rt, p).await? == 3, "held counters");
	ok!(rt.unload(u));
	ensure!(live_count(&mut rt, p).await? == 0, "counters left after unloading the holder");
	Ok(())
}

/// A resource owned by one component, passed through a second to a third.
pub async fn resources_through_a_relay(f: &Fixtures) -> Result {
	let mut rt = runtime(false);
	let p = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	ok!(rt.load("counter-relay", &f["counter_relay"]).await);
	let u = ok!(rt.load("relay-user", &f["relay_user"]).await);
	let out = ok!(rt.call(u, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("bumped=6 total=7 after=0")], "run {out:?}");
	ensure!(live_count(&mut rt, p).await? == 0, "leaked counters");
	Ok(())
}

/// The host's entities: (last rep, rep -> (name, x), drops of entities that didn't exist).
pub type Entities = Arc<Mutex<(u32, HashMap<u32, (String, i32)>, u32)>>;

/// A runtime whose host defines `test:fixtures/game` and its `entity` resource.
pub fn game_runtime() -> (Runtime, Entities, ResourceType) {
	let mut rt = runtime(false);
	let world: Entities = Arc::default();
	let game = "test:fixtures/game@0.1.0";
	let w = world.clone();
	let entity = rt.host_resource(game, "entity", move |rep| {
		let mut w = w.lock().unwrap();
		if w.1.remove(&rep).is_none() {
			w.2 += 1;
		}
	})
	.unwrap();
	let spawn = move |world: &Entities, name: String, x: i32| {
		let mut w = world.lock().unwrap();
		w.0 += 1;
		let rep = w.0;
		w.1.insert(rep, (name, x));
		entity.own(rep)
	};
	let w = world.clone();
	rt.host_func(game, "[constructor]entity", move |args| match args {
		[Val::String(name)] => Ok(vec![spawn(&w, name.clone(), 0)]),
		other => Err(format!("constructor args {other:?}")),
	})
	.unwrap();
	let w = world.clone();
	rt.host_func(game, "[static]entity.spawn", move |args| match args {
		[Val::S32(x)] => Ok(vec![spawn(&w, format!("spawned{x}"), *x)]),
		other => Err(format!("spawn args {other:?}")),
	})
	.unwrap();
	let w = world.clone();
	rt.host_func(game, "[method]entity.name", move |args| {
		let rep = args[0].as_resource(entity).ok_or("not an entity")?;
		let w = w.lock().unwrap();
		Ok(vec![Val::String(w.1.get(&rep).ok_or("no such entity")?.0.clone())])
	})
	.unwrap();
	let w = world.clone();
	rt.host_func(game, "[method]entity.move-by", move |args| match args {
		[e, Val::S32(dx)] => {
			let rep = e.as_resource(entity).ok_or("not an entity")?;
			let mut w = w.lock().unwrap();
			let ent = w.1.get_mut(&rep).ok_or("no such entity")?;
			ent.1 += dx;
			Ok(vec![Val::S32(ent.1)])
		}
		other => Err(format!("move-by args {other:?}")),
	})
	.unwrap();
	let w = world.clone();
	rt.host_func(game, "despawn", move |args| match args {
		[Val::Resource(r)] if r.is_owned() && r.ty() == entity => {
			w.lock().unwrap().1.remove(&r.rep());
			Ok(vec![])
		}
		other => Err(format!("despawn args {other:?}")),
	})
	.unwrap();
	let w = world.clone();
	rt.host_func(game, "count", move |_| Ok(vec![Val::U32(w.lock().unwrap().1.len() as u32)])).unwrap();
	(rt, world, entity)
}

/// Resources defined by the host: constructors, methods, statics, own handles given back
/// to the host, drops, handles passed to and returned from `Runtime::call`, and handles
/// moving between components.
pub async fn host_resources(f: &Fixtures) -> Result {
	let (mut rt, world, entity) = game_runtime();
	let count = || world.lock().unwrap().1.len();
	let m = ok!(rt.load("host-mod", &f["host_mod"]).await);
	let out = ok!(rt.call(m, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("a x=5 y=7 counts=2,1,0")], "run {out:?}");
	ensure!(count() == 0, "entities left: {}", count());

	// A handle returned to the host belongs to it; the host can lend it back.
	let keeper = "test:fixtures/keeper";
	let out = ok!(rt.call(m, keeper, "handoff", &[]).await);
	let [Val::Resource(r)] = out.as_slice() else { return Err(format!("handoff {out:?}")) };
	ensure!(r.is_owned() && r.ty() == entity && count() == 1, "handoff {r:?}");
	let out = ok!(rt.call(m, keeper, "inspect", &[Val::Resource(r.borrow())]).await);
	ensure!(out == [Val::from("handed at 0")], "inspect {out:?}");
	world.lock().unwrap().1.remove(&r.rep());

	// From one component to another, then back to the host.
	let u = ok!(rt.load("host-mod-user", &f["host_mod_user"]).await);
	let out = ok!(rt.call(u, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("handed at 0 held=1 after=0")], "user run {out:?}");
	ensure!(count() == 0, "entities left: {}", count());

	// Unloading drops what a component still holds. In browsers that happens when the
	// garbage collector gets to it, so only check it natively.
	ok!(rt.call(m, keeper, "keep", &[Val::U32(3)]).await);
	ensure!(count() == 3, "kept {}", count());
	ok!(rt.unload_with_dependents(m));
	if !cfg!(target_family = "wasm") {
		ensure!(count() == 0, "entities left after unload: {}", count());
	}
	let bad = world.lock().unwrap().2;
	ensure!(bad == 0, "{bad} drops of entities that didn't exist");
	Ok(())
}

/// The same calls as `host_interface_and_values` and `host_resources`, through bindings
/// generated by `bindgen!`: records, variants, results, a host trait, and a host resource.
pub async fn typed_bindings(f: &Fixtures) -> Result {
	use provider_world::test::fixtures::{log, math};

	struct Logger(Mutex<Vec<String>>);
	impl log::Host for Logger {
		fn log(&self, msg: String) -> std::result::Result<(), String> {
			self.0.lock().unwrap().push(msg);
			Ok(())
		}
	}

	let mut rt = runtime(false);
	let logger = Arc::new(Logger(Mutex::new(Vec::new())));
	ok!(log::add_to_runtime(&mut rt, logger.clone()));
	let m = math::Exports::from(ok!(rt.load("provider", &f["provider"]).await));
	ensure!(ok!(m.add(&mut rt, 1, 2).await) == 3, "add");
	let greeting = ok!(m.greet(&mut rt, "typed".into()).await);
	ensure!(greeting == "hello, typed!", "greet {greeting:?}");
	ensure!(*logger.0.lock().unwrap() == ["greeting typed"], "log {:?}", logger.0.lock().unwrap());
	let moved = ok!(m.translate(&mut rt, math::Point { x: 1, y: 5 }, 10).await);
	ensure!(moved == math::Point { x: 11, y: 5 }, "translate {moved:?}");
	ensure!(ok!(m.area(&mut rt, math::Shape::Circle(2)).await) == Ok(12), "area circle");
	let empty = ok!(m.area(&mut rt, math::Shape::Empty).await);
	ensure!(empty == Err("empty shape".to_string()), "area empty {empty:?}");

	use host_mod_world::test::fixtures::{app, game, keeper};

	/// Last rep, and rep -> (name, x).
	type World = (u32, HashMap<u32, (String, i32)>);
	#[derive(Default)]
	struct Game(Mutex<World>);
	impl Game {
		fn spawn(&self, name: String, x: i32) -> game::Entity {
			let mut g = self.0.lock().unwrap();
			g.0 += 1;
			let rep = g.0;
			g.1.insert(rep, (name, x));
			game::Entity::new(rep)
		}
		fn with<T>(&self, e: &game::Entity, f: impl FnOnce(&mut (String, i32)) -> T) -> std::result::Result<T, String> {
			self.0.lock().unwrap().1.get_mut(&e.rep()).map(f).ok_or_else(|| "no such entity".to_string())
		}
	}
	impl game::Host for Game {
		fn entity_drop(&self, handle: game::Entity) {
			self.0.lock().unwrap().1.remove(&handle.rep());
		}
		fn entity_new(&self, name: String) -> std::result::Result<game::Entity, String> {
			Ok(self.spawn(name, 0))
		}
		fn entity_name(&self, this: &game::Entity) -> std::result::Result<String, String> {
			self.with(this, |e| e.0.clone())
		}
		fn entity_move_by(&self, this: &game::Entity, dx: i32) -> std::result::Result<i32, String> {
			self.with(this, |e| {
				e.1 += dx;
				e.1
			})
		}
		fn entity_spawn(&self, x: i32) -> std::result::Result<game::Entity, String> {
			Ok(self.spawn(format!("spawned{x}"), x))
		}
		fn despawn(&self, e: game::Entity) -> std::result::Result<(), String> {
			self.entity_drop(e);
			Ok(())
		}
		fn count(&self) -> std::result::Result<u32, String> {
			Ok(self.0.lock().unwrap().1.len() as u32)
		}
	}

	let mut rt = runtime(false);
	let world = Arc::new(Game::default());
	ok!(game::add_to_runtime(&mut rt, world.clone()));
	let m = ok!(rt.load("host-mod", &f["host_mod"]).await);
	let out = ok!(app::Exports::from(m).run(&mut rt).await);
	ensure!(out == "a x=5 y=7 counts=2,1,0", "run {out:?}");
	let keeper = keeper::Exports::from(m);
	let e: game::Entity = ok!(keeper.handoff(&mut rt).await);
	let seen = ok!(keeper.inspect(&mut rt, &e).await);
	ensure!(seen == "handed at 0", "inspect {seen:?}");
	game::Host::entity_drop(&*world, e);
	ensure!(world.0.lock().unwrap().1.is_empty(), "entities left");

	// A resource a component defines, held by the host through typed handles.
	use counter_world::test::fixtures::counters;
	let mut rt = runtime(false);
	let c = counters::Exports::from(ok!(rt.load("counter-provider", &f["counter_provider"]).await));
	let k: counters::Counter = ok!(c.counter_new(&mut rt, 5).await);
	ensure!(ok!(c.counter_increment(&mut rt, &k).await) == 6, "increment");
	let (list, extra) = ok!(c.split(&mut rt, &k).await);
	let values = [ok!(c.counter_get(&mut rt, &list[1]).await), ok!(c.counter_get(&mut rt, extra.as_ref().unwrap()).await)];
	ensure!(values == [12, 18] && ok!(c.live(&mut rt).await) == 4, "split {values:?}");
	drop((list, extra));
	ensure!(ok!(c.live(&mut rt).await) == 1, "after dropping the split");
	ensure!(ok!(c.consume(&mut rt, k).await) == 6 && ok!(c.live(&mut rt).await) == 0, "consume");
	Ok(())
}

/// Component-defined resources held by the host as `Val`s: constructors, methods and
/// statics through `Runtime::call`, resources inside results, drops when the last `Val`
/// goes, giving a handle away, and handles from a component that doesn't own them.
pub async fn component_resources_as_vals(f: &Fixtures) -> Result {
	let mut rt = runtime(false);
	let p = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	let counters = "test:fixtures/counters";
	let out = ok!(rt.call(p, counters, "[constructor]counter", &[Val::U32(5)]).await);
	let [Val::Resource(c)] = out.as_slice() else { return Err(format!("constructor {out:?}")) };
	let c = c.clone();
	drop(out);
	ensure!(c.is_owned() && c.is_component_defined(), "{c:?}");
	ensure!(live_count(&mut rt, p).await? == 1, "one counter");

	let out = ok!(rt.call(p, counters, "[method]counter.increment", &[Val::Resource(c.borrow())]).await);
	ensure!(out == [Val::U32(6)], "increment {out:?}");
	let merged = ok!(rt.call(p, counters, "[static]counter.merge", &[Val::Resource(c.borrow()), Val::Resource(c.borrow())]).await);
	let [Val::Resource(m)] = merged.as_slice() else { return Err(format!("merge {merged:?}")) };
	let out = ok!(rt.call(p, counters, "[method]counter.get", &[Val::Resource(m.borrow())]).await);
	ensure!(out == [Val::U32(12)], "merged {out:?}");

	// Resources inside results; dropping the values drops them in their owner.
	let split = ok!(rt.call(p, counters, "split", &[Val::Resource(c.borrow())]).await);
	ensure!(live_count(&mut rt, p).await? == 5, "after split");
	drop((split, merged));
	ensure!(live_count(&mut rt, p).await? == 1, "after dropping the results");

	// Giving it away: the owner takes it, and the host's handle is spent.
	let out = ok!(rt.call(p, counters, "consume", &[Val::Resource(c.clone())]).await);
	ensure!(out == [Val::U32(6)] && live_count(&mut rt, p).await? == 0, "consume {out:?}");
	let err = rt.call(p, counters, "[method]counter.get", &[Val::Resource(c.borrow())]).await.err();
	ensure!(matches!(err, Some(Error::Type(_))), "use after giving away: {err:?}");

	// From a component that doesn't own it, used with the owner directly, then given to it.
	let relay = ok!(rt.load("counter-relay", &f["counter_relay"]).await);
	let r = "test:fixtures/relay";
	let out = ok!(rt.call(relay, r, "make", &[Val::U32(5)]).await);
	let [Val::Resource(d)] = out.as_slice() else { return Err(format!("make {out:?}")) };
	let d = d.clone();
	drop(out);
	ensure!(ok!(rt.call(relay, r, "bump", &[Val::Resource(d.borrow())]).await) == [Val::U32(6)], "bump");
	let out = ok!(rt.call(p, counters, "[method]counter.get", &[Val::Resource(d.borrow())]).await);
	ensure!(out == [Val::U32(6)], "get from the owner {out:?}");
	let out = ok!(rt.call(relay, r, "total", &[Val::List(vec![Val::Resource(d)])]).await);
	ensure!(out == [Val::U32(6)] && live_count(&mut rt, p).await? == 0, "total {out:?}");
	Ok(())
}

thread_local! {
	/// What the `registry` host interface holds. A thread-local because `Val` isn't `Send`,
	/// so it can't go in a host function's captured state; host functions run on the
	/// thread that called into the runtime.
	static REGISTRY: std::cell::RefCell<Vec<Val>> = const { std::cell::RefCell::new(Vec::new()) };
	static PEEKED: std::cell::RefCell<Option<Val>> = const { std::cell::RefCell::new(None) };
}

/// Component-defined resources as host function values: a component gives the host its
/// counters (owned by a third component), the host gives one back, keeps the other past
/// the component's unload, and uses it with the owner.
pub async fn component_resources_in_host_functions(f: &Fixtures) -> Result {
	let mut rt = runtime(false);
	let registry = "test:fixtures/registry@0.1.0";
	ok!(rt.host_func(registry, "deposit", |args| match args {
		[Val::Resource(r)] if r.is_owned() && r.is_component_defined() => {
			Ok(vec![Val::U32(REGISTRY.with(|h| {
				h.borrow_mut().push(Val::Resource(r.clone()));
				h.borrow().len() as u32
			}))])
		}
		other => Err(format!("deposit {other:?}")),
	}));
	ok!(rt.host_func(registry, "withdraw", |_| {
		Ok(vec![Val::Option(REGISTRY.with(|h| h.borrow_mut().pop()).map(Box::new))])
	}));
	ok!(rt.host_func(registry, "peek", |args| match args {
		[Val::Resource(r)] if !r.is_owned() => {
			PEEKED.with(|p| *p.borrow_mut() = Some(Val::Resource(r.clone())));
			Ok(vec![Val::Bool(r.is_component_defined())])
		}
		other => Err(format!("peek {other:?}")),
	}));
	REGISTRY.with(|h| h.borrow_mut().clear());

	let p = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	let u = ok!(rt.load("registry-user", &f["registry_user"]).await);
	let out = ok!(rt.call(u, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("held=1,2 seen=true back=Some(10)")], "run {out:?}");
	ensure!(live_count(&mut rt, p).await? == 1, "only the host's counter is left");

	// A borrow only lasts for the host call.
	let peeked = PEEKED.with(|p| p.borrow_mut().take());
	let Some(Val::Resource(peeked)) = peeked else { return Err(format!("peeked {peeked:?}")) };
	let err = rt.call(p, "test:fixtures/counters", "[method]counter.get", &[Val::Resource(peeked)]).await.err();
	ensure!(matches!(err, Some(Error::Type(_))), "borrow used after the call: {err:?}");

	// The host's counter outlives the component that gave it, and works with its owner.
	ok!(rt.unload(u));
	ensure!(live_count(&mut rt, p).await? == 1, "after unloading the user");
	let held = REGISTRY.with(|h| h.borrow().first().cloned());
	let Some(Val::Resource(held)) = held else { return Err(format!("held {held:?}")) };
	let out = ok!(rt.call(p, "test:fixtures/counters", "[method]counter.get", &[Val::Resource(held.borrow())]).await);
	ensure!(out == [Val::U32(6)], "get {out:?}");
	drop(held);
	REGISTRY.with(|h| h.borrow_mut().clear());
	ensure!(live_count(&mut rt, p).await? == 0, "dropped by the host");

	// The same through typed bindings.
	use registry_world::test::fixtures::{counters::Counter, registry};
	thread_local! {
		static TYPED: std::cell::RefCell<Vec<Counter>> = const { std::cell::RefCell::new(Vec::new()) };
	}
	struct Registry;
	impl registry::Host for Registry {
		fn deposit(&self, c: Counter) -> std::result::Result<u32, String> {
			Ok(TYPED.with(|h| {
				h.borrow_mut().push(c);
				h.borrow().len() as u32
			}))
		}
		fn withdraw(&self) -> std::result::Result<Option<Counter>, String> {
			Ok(TYPED.with(|h| h.borrow_mut().pop()))
		}
		fn peek(&self, c: &Counter) -> std::result::Result<bool, String> {
			Ok(c.rep() != 0)
		}
	}
	let mut rt = runtime(false);
	ok!(registry::add_to_runtime(&mut rt, Arc::new(Registry)));
	let p = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	let u = ok!(rt.load("registry-user", &f["registry_user"]).await);
	let out = ok!(rt.call(u, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("held=1,2 seen=true back=Some(10)")], "typed run {out:?}");
	use counter_world::test::fixtures::counters as provider;
	let counters = provider::Exports::from(p);
	// Each world's bindings have their own handle struct; they wrap the same handle.
	let held = TYPED.with(|h| h.borrow_mut().pop()).map(|c| provider::Counter(c.0));
	let Some(held) = held else { return Err("typed: nothing held".into()) };
	ensure!(ok!(counters.counter_get(&mut rt, &held).await) == 6, "typed get");
	drop(held);
	ensure!(live_count(&mut rt, p).await? == 0, "typed: dropped by the host");
	Ok(())
}

/// Host functions defined with `host_func_with_caller` learn which component called them,
/// including during instantiation and after a reload (which keeps the id).
pub async fn host_function_caller(f: &Fixtures) -> Result {
	let seen = Arc::new(Mutex::new(Vec::new()));
	let mut rt = runtime(false);
	let s = seen.clone();
	ok!(rt.host_func_with_caller("test:fixtures/log", "log", move |caller, _| {
		s.lock().unwrap().push(caller);
		Ok(vec![])
	}));
	let a = ok!(rt.load("provider", &f["provider"]).await);
	let b = ok!(rt.load("provider", &f["provider"]).await);
	ensure!(a != b, "same id twice");
	let math = "test:fixtures/math";
	ok!(rt.call(b, math, "greet", &["b".into()]).await);
	ok!(rt.call(a, math, "greet", &["a".into()]).await);
	ok!(rt.reload(a, &f["provider"]).await);
	ok!(rt.call(a, math, "greet", &["a".into()]).await);
	let got = seen.lock().unwrap().clone();
	ensure!(got == [b, a, a], "callers {got:?}, expected [{b}, {a}, {a}]");
	Ok(())
}

/// Loading the same bytes again reuses the compiled (natively) or transpiled (browser)
/// component. Instances must still be separate: their own state, and a trap in one
/// doesn't stop the other.
pub async fn same_component_twice(f: &Fixtures) -> Result {
	let mut rt = runtime(false);
	let a = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	let b = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	let counters = "test:fixtures/counters";
	let kept = ok!(rt.call(a, counters, "[constructor]counter", &[Val::U32(1)]).await);
	ensure!(live_count(&mut rt, a).await? == 1 && live_count(&mut rt, b).await? == 0, "state is shared");
	drop(kept);

	let mut rt = Runtime::new(Config { fuel: Some(1_000_000), ..Config::default() }).unwrap();
	let x = ok!(rt.load("spin", &f["spin"]).await);
	let y = ok!(rt.load("spin", &f["spin"]).await);
	for id in [x, y] {
		let err = rt.call(id, "test:fixtures/app", "run", &[]).await.err();
		ensure!(matches!(err, Some(Error::OutOfFuel)), "{id}: {err:?}");
	}
	Ok(())
}

/// Functions imported and exported at the top level of a world, untyped and typed. The
/// host provides top-level imports as its `""` interface.
pub async fn top_level_functions(f: &Fixtures) -> Result {
	let logged = Arc::new(Mutex::new(Vec::new()));
	let mut rt = runtime(false);
	rt.host_func("", "scale", |args| match args {
		[Val::U32(x)] => Ok(vec![Val::U32(x * 10)]),
		other => Err(format!("scale {other:?}")),
	})
	.unwrap();
	let l = logged.clone();
	rt.host_func("", "log-line", move |args| {
		l.lock().unwrap().push(args[0].as_str().unwrap_or_default().to_string());
		Ok(vec![])
	})
	.unwrap();
	let id = ok!(rt.load("toplevel", &f["toplevel"]).await);
	let out = ok!(rt.call(id, "", "run", &[Val::U32(4)]).await);
	ensure!(out == [Val::from("40")], "run {out:?}");
	ensure!(*logged.lock().unwrap() == ["scaled 4 to 40"], "log {:?}", logged.lock().unwrap());

	struct Host;
	impl toplevel_world::Host for Host {
		fn log_line(&self, _msg: String) -> std::result::Result<(), String> {
			Ok(())
		}
		fn scale(&self, x: u32) -> std::result::Result<u32, String> {
			Ok(x + 1)
		}
	}
	let mut rt = runtime(false);
	ok!(toplevel_world::add_to_runtime(&mut rt, Arc::new(Host)));
	let id = ok!(rt.load("toplevel", &f["toplevel"]).await);
	let out = ok!(toplevel_world::Exports::from(id).run(&mut rt, 4).await);
	ensure!(out == "5", "typed run {out:?}");
	Ok(())
}

/// Reading a component's imports and exports without loading it, and refusing imports
/// its `Config::allow_imports` doesn't allow.
pub async fn inspect_and_permissions(f: &Fixtures) -> Result {
	let info = ok!(inspect(&f["provider"]));
	let names = |v: &[crosscomponent::InterfaceName]| v.iter().map(|i| i.to_string()).collect::<Vec<_>>();
	ensure!(names(&info.exports) == ["test:fixtures/math@0.1.0"], "exports {:?}", info.exports);
	let required: Vec<String> = info.requires().map(|i| i.to_string()).collect();
	ensure!(required == ["test:fixtures/log@0.1.0"], "requires {required:?}");
	ensure!(info.imports.iter().any(|i| i.base == "wasi:cli/stdout"), "wasi imports {:?}", info.imports);
	let top = ok!(inspect(&f["toplevel"]));
	ensure!(top.import_funcs == ["log-line", "scale"] && top.export_funcs == ["run"], "{top:?}");
	ensure!(matches!(inspect(b"not wasm"), Err(Error::Invalid(_))), "garbage");

	let mut rt = runtime(true);
	let with = |allow: Option<Vec<String>>| Config { allow_imports: allow, ..capture() };
	let denied = |r: std::result::Result<crosscomponent::ComponentId, Error>| match r {
		Err(Error::Denied { import, .. }) => Some(import),
		_ => None,
	};
	let r = rt.load_with("provider", &f["provider"], with(Config::allow_imports(&[]))).await;
	ensure!(denied(r) == Some("test:fixtures/log@0.1.0".into()), "log not allowed");
	let r = rt.load_with("provider", &f["provider"], with(Some(vec!["test:fixtures/log".into()]))).await;
	ensure!(denied(r).is_some_and(|i| i.starts_with("wasi:")), "wasi not allowed");
	ok!(rt.load_with("provider", &f["provider"], with(Config::allow_imports(&["test:fixtures/log"]))).await);
	ok!(rt.load_with("provider", &f["provider"], with(Config::allow_imports(&["test:fixtures/*"]))).await);
	ok!(rt.load_with("provider", &f["provider"], with(Some(vec!["*".into()]))).await);

	rt.host_func("", "scale", |_| Ok(vec![Val::U32(0)])).unwrap();
	rt.host_func("", "log-line", |_| Ok(vec![])).unwrap();
	let r = rt.load_with("toplevel", &f["toplevel"], with(Config::allow_imports(&["scale"]))).await;
	ensure!(denied(r) == Some("log-line".into()), "log-line not allowed");
	ok!(rt.load_with("toplevel", &f["toplevel"], with(Config::allow_imports(&["scale", "log-line"]))).await);
	Ok(())
}

/// Loading a batch in dependency order, choosing between providers, rolling back a batch
/// that fails, and reloading a component in place (its dependents are reloaded too).
pub async fn load_order_and_reload(f: &Fixtures) -> Result {
	// Given in the wrong order: the consumer imports from the provider.
	let mut rt = runtime(true);
	let ids = ok!(rt.load_all(&[("consumer", &f["consumer"][..]), ("provider", &f["provider"][..])]).await);
	ensure!(ok!(rt.dependencies(ids[0])) == [ids[1]], "order {ids:?}");
	ok!(rt.call(ids[0], "test:fixtures/app", "run", &[]).await);

	// Two providers of the same interface: ambiguous until one is chosen.
	let mut rt = runtime(true);
	let batch = [("a", &f["provider"][..]), ("b", &f["provider"][..]), ("consumer", &f["consumer"][..])];
	let err = rt.load_all(&batch).await.err();
	ensure!(matches!(&err, Some(Error::Ambiguous { providers, .. }) if providers == &["a", "b"]), "{err:?}");
	ok!(rt.set_provider("test:fixtures/math", Some("b")));
	let ids = ok!(rt.load_all(&batch).await);
	ensure!(ok!(rt.dependencies(ids[2])) == [ids[1]], "chose b");

	// A batch that fails leaves nothing behind.
	let mut rt = runtime(true);
	let batch = [("provider", &f["provider"][..]), ("counter-user", &f["counter_user"][..])];
	let err = rt.load_all(&batch).await.err();
	ensure!(matches!(err, Some(Error::UnresolvedImport { .. })) && rt.components().is_empty(), "{err:?}");

	// Reloading the provider reloads its dependent, so both start over with the same ids.
	let mut rt = runtime(false);
	let p = ok!(rt.load("counter-provider", &f["counter_provider"]).await);
	let u = ok!(rt.load("counter-user", &f["counter_user"]).await);
	ok!(rt.call(u, "test:fixtures/holder", "hold", &[Val::U32(3)]).await);
	ensure!(live_count(&mut rt, p).await? == 3, "held");
	ok!(rt.reload(p, &f["counter_provider"]).await);
	ensure!(rt.components() == [p, u] && live_count(&mut rt, p).await? == 0, "reloaded");
	let out = ok!(rt.call(u, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("a=2 alive=3 consumed=12 split=12 after=0")], "user after reload {out:?}");

	// A version its dependent can't link to: everything goes back as it was.
	let err = rt.reload(p, &f["provider"]).await.err();
	ensure!(matches!(err, Some(Error::UnresolvedImport { .. })), "{err:?}");
	ensure!(rt.components() == [p, u], "restored {:?}", rt.components());
	let out = ok!(rt.call(u, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("a=2 alive=3 consumed=12 split=12 after=0")], "user after rollback {out:?}");
	Ok(())
}

/// `Config::timeout`: a runaway loop with no fuel limit stops at the deadline, a guest
/// that sleeps can't hold the host, and the deadline is per call.
pub async fn timeout(f: &Fixtures) -> Result {
	use std::time::Duration;
	let quick = Config { timeout: Some(Duration::from_millis(200)), ..Config::default() };
	let mut rt = Runtime::new(quick.clone()).unwrap();
	let id = ok!(rt.load("spin", &f["spin"]).await);
	let err = rt.call(id, "test:fixtures/app", "run", &[]).await.err();
	ensure!(matches!(err, Some(Error::Timeout)), "spin: {err:?}");

	// Natively a sleep past the deadline ends the call at once. In browsers a guest can't
	// block (its sleep returns at once), so it simply finishes.
	let id = ok!(rt.load("sleeper", &f["sleeper"]).await);
	#[cfg(not(target_family = "wasm"))]
	let started = std::time::Instant::now();
	let r = rt.call(id, "test:fixtures/app", "run", &[]).await;
	if cfg!(target_family = "wasm") {
		ensure!(matches!(r, Ok(_) | Err(Error::Timeout)), "sleeper: {r:?}");
	} else {
		ensure!(matches!(r, Err(Error::Timeout)), "sleeper: {r:?}");
	}
	#[cfg(not(target_family = "wasm"))]
	ensure!(started.elapsed() < Duration::from_secs(5), "sleeper held the host for {:?}", started.elapsed());

	// With `blocking_sleeps`, browsers wait too: a sleep past the deadline ends the call at
	// once, as natively, and a shorter one really waits.
	let blocking = Config { blocking_sleeps: true, ..quick.clone() };
	let id = match rt.load_with("sleeper", &f["sleeper"], blocking.clone()).await {
		// Pre-transpiled components (the lean browser build) can't use blocking sleeps.
		Err(Error::Unsupported(m)) if m.contains("pre-transpiled") => None,
		r => Some(ok!(r)),
	};
	if let Some(id) = id {
		let started = now_ms();
		let r = rt.call(id, "test:fixtures/app", "run", &[]).await;
		ensure!(matches!(r, Err(Error::Timeout)), "blocking sleeper: {r:?}");
		let held = now_ms() - started;
		ensure!(held.total_cmp(&1000.0).is_lt(), "the sleep held the call for {held} ms");
		let r = rt.call(id, "test:fixtures/app", "run", &[]).await;
		ensure!(matches!(r, Err(Error::Trap(_))), "after the timeout: {r:?}");

		let short = Config { args: vec!["sleeper".into(), "60".into()], ..blocking };
		let id = ok!(rt.load_with("sleeper", &f["sleeper"], short).await);
		let started = now_ms();
		let out = ok!(rt.call(id, "test:fixtures/app", "run", &[]).await);
		let took = now_ms() - started;
		ensure!(out == [Val::from("woke")], "short sleep: {out:?}");
		ensure!(took.total_cmp(&55.0).is_ge(), "a 60 ms sleep took {took} ms");
	}

	// Each call gets the whole timeout, also calls from one component into another.
	let mut rt = runtime(true);
	let config = Config { timeout: Some(Duration::from_secs(2)), ..capture() };
	ok!(rt.load_with("provider", &f["provider"], config.clone()).await);
	let c = ok!(rt.load_with("consumer", &f["consumer"], config).await);
	for _ in 0..20 {
		ok!(rt.call(c, "test:fixtures/app", "run", &[]).await);
	}
	Ok(())
}

/// A future that is pending once before it completes, so an async host function really
/// waits: natively the thread parks, in browsers the guest is suspended (JSPI).
struct YieldOnce(bool);

impl std::future::Future for YieldOnce {
	type Output = ();
	fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
		if self.0 {
			return std::task::Poll::Ready(());
		}
		self.0 = true;
		cx.waker().wake_by_ref();
		std::task::Poll::Pending
	}
}

/// Async host functions: the guest waits for them, components linked to one that imports
/// them wait too, errors fail the call, and `Config::timeout` covers the wait.
pub async fn async_host_functions(f: &Fixtures) -> Result {
	use std::time::Duration;
	let logged = Arc::new(Mutex::new(Vec::new()));
	let mut rt = Runtime::new(capture()).unwrap();
	let l = logged.clone();
	ok!(rt.host_func_async("test:fixtures/log", "log", move |caller, args| {
		let l = l.clone();
		async move {
			YieldOnce(false).await;
			l.lock().unwrap().push((caller, args[0].as_str().unwrap_or_default().to_string()));
			Ok(vec![])
		}
	}));
	let p = match rt.load("provider", &f["provider"]).await {
		// Pre-transpiled components (the lean browser build) can't import async functions.
		Err(Error::Unsupported(m)) if m.contains("pre-transpiled") => return Ok(()),
		r => ok!(r),
	};
	let r = ok!(rt.call(p, "test:fixtures/math", "greet", &["async".into()]).await);
	ensure!(r == [Val::from("hello, async!")], "greet {r:?}");
	let r = ok!(rt.call(p, "test:fixtures/math", "add", &[1u32.into(), 2u32.into()]).await);
	ensure!(r == [Val::U32(3)], "add {r:?}");
	// The consumer imports from the provider, so it waits too.
	let c = ok!(rt.load("consumer", &f["consumer"]).await);
	let out = ok!(rt.call(c, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("42 hello, consumer! (6, 3) Ok(18) Err(\"empty shape\")")], "run {out:?}");
	let got = logged.lock().unwrap().clone();
	ensure!(got == [(p, "greeting async".to_string()), (p, "greeting consumer".to_string())], "logged {got:?}");

	let mut rt = Runtime::new(capture()).unwrap();
	ok!(rt.host_func_async("test:fixtures/log", "log", |_, _| async {
		YieldOnce(false).await;
		Err("no logging".to_string())
	}));
	let p = ok!(rt.load("provider", &f["provider"]).await);
	let err = rt.call(p, "test:fixtures/math", "greet", &["x".into()]).await.err();
	ensure!(matches!(&err, Some(Error::Host(m)) if m == "no logging"), "host error: {err:?}");

	// A wait past the deadline ends the call.
	let mut rt = Runtime::new(Config { timeout: Some(Duration::from_millis(100)), ..capture() }).unwrap();
	ok!(rt.host_func_async("test:fixtures/log", "log", |_, _| std::future::pending()));
	let p = ok!(rt.load("provider", &f["provider"]).await);
	let err = rt.call(p, "test:fixtures/math", "greet", &["x".into()]).await.err();
	ensure!(matches!(err, Some(Error::Timeout)), "timeout: {err:?}");
	let after = rt.call(p, "test:fixtures/math", "add", &[1u32.into(), 2u32.into()]).await;
	// The timeout trapped the component, as on every backend: it can only be unloaded.
	ensure!(matches!(after, Err(Error::Trap(_))), "after timeout: {after:?}");
	Ok(())
}

/// Calls into a runtime while one of its calls is suspended in an async host function
/// (`Runtime::caller`): forwarding between two runtimes and back, and reentrancy.
pub async fn nested_calls(f: &Fixtures) -> Result {
	let math = "test:fixtures/math";
	// Runtime 1: a provider, p1.
	let mut rt1 = runtime(true);
	let p1 = match rt1.load("provider", &f["provider"]).await {
		Ok(id) => id,
		Err(e) => return Err(format!("loading p1: {e}")),
	};
	let back = rt1.caller();

	// Runtime 2: a provider, p2, whose `log` calls back into runtime 1.
	let mut rt2 = Runtime::new(capture()).unwrap();
	let nested = Arc::new(Mutex::new(Vec::new()));
	let n = nested.clone();
	ok!(rt2.host_func_async("test:fixtures/log", "log", move |_, _| {
		let n = n.clone();
		async move {
			let r = back.call(p1, "test:fixtures/math", "add", &[Val::U32(1), Val::U32(2)]).await;
			n.lock().unwrap().push(format!("{r:?}"));
			Ok(vec![])
		}
	}));
	let p2 = match rt2.load("provider", &f["provider"]).await {
		// Pre-transpiled components (the lean browser build) can't import async functions.
		Err(Error::Unsupported(m)) if m.contains("pre-transpiled") => return Ok(()),
		r => ok!(r),
	};

	// Runtime 1 gets `math` from runtime 2: a consumer there, c1, calls p2 through it.
	let forward = rt2.caller();
	let funcs = ok!(inspect(&f["provider"])).functions.remove("test:fixtures/math@0.1.0").unwrap_or_default();
	ensure!(funcs == ["add", "greet", "translate", "area"], "math functions {funcs:?}");
	ok!(rt1.forward_interface(math, &funcs, move |_, func, args| async move {
		forward.call(p2, "test:fixtures/math", &func, &args).await.map_err(|e| e.to_string())
	}));
	let c1 = ok!(rt1.load("consumer", &f["consumer"]).await);
	// c1 (runtime 1) -> p2 (runtime 2) -> log -> p1 (runtime 1, while c1 waits).
	let out = ok!(rt1.call(c1, "test:fixtures/app", "run", &[]).await);
	ensure!(out == [Val::from("42 hello, consumer! (6, 3) Ok(18) Err(\"empty shape\")")], "run {out:?}");
	let got = nested.lock().unwrap().clone();
	ensure!(got == ["Ok([U32(3)])"], "nested calls {got:?}");

	// Calling a component that is waiting is reentrant: p2 -> log -> p2.
	let mut rt = Runtime::new(capture()).unwrap();
	let me = rt.caller();
	let id = Arc::new(Mutex::new(None));
	let (i, n) = (id.clone(), nested.clone());
	ok!(rt.host_func_async("test:fixtures/log", "log", move |_, _| {
		let (i, n) = (i.clone(), n.clone());
		async move {
			let target = i.lock().unwrap().expect("loaded");
			let r = me.call(target, "test:fixtures/math", "add", &[Val::U32(1), Val::U32(2)]).await;
			n.lock().unwrap().push(format!("{}", matches!(r, Err(Error::Reentrant(_)))));
			Ok(vec![])
		}
	}));
	let p = ok!(rt.load("provider", &f["provider"]).await);
	*id.lock().unwrap() = Some(p);
	let r = ok!(rt.call(p, math, "greet", &["x".into()]).await);
	ensure!(r == [Val::from("hello, x!")], "greet {r:?}");
	let got = nested.lock().unwrap().clone();
	ensure!(got.last().map(String::as_str) == Some("true"), "reentrant call: {got:?}");

	// Once the runtime is gone, its callers fail.
	drop(rt);
	let r = me.call(p, math, "add", &[Val::U32(1), Val::U32(2)]).await;
	ensure!(matches!(r, Err(Error::Unsupported(_))), "after drop: {r:?}");
	Ok(())
}

/// Milliseconds on a clock that works on every target.
fn now_ms() -> f64 {
	#[cfg(target_family = "wasm")]
	return js_sys::Date::now();
	#[cfg(not(target_family = "wasm"))]
	{
		use std::sync::OnceLock;
		static START: OnceLock<std::time::Instant> = OnceLock::new();
		START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
	}
}

/// `list<u8>` as `Val::Bytes`: in and out of components and host functions, empty, nested,
/// and through typed bindings.
pub async fn bytes(f: &Fixtures) -> Result {
	let mut rt = runtime(false);
	rt.host_func("test:fixtures/blob-host@0.1.0", "transform", |args| match args {
		[Val::Bytes(b)] => Ok(vec![Val::Bytes(b.iter().map(|x| x.wrapping_add(1)).collect())]),
		other => Err(format!("transform got {other:?}")),
	})
	.unwrap();
	let id = ok!(rt.load("bytes", &f["bytes"]).await);
	let blob = "test:fixtures/blob";

	let big: Vec<u8> = (0..=255u8).cycle().take(1 << 16).collect();
	let r = ok!(rt.call(id, blob, "reverse", &[Val::Bytes(big.clone())]).await);
	let mut want = big.clone();
	want.reverse();
	ensure!(r.len() == 1 && r[0].as_bytes() == Some(&want[..]), "reverse");
	let r = ok!(rt.call(id, blob, "reverse", &[Val::Bytes(vec![])]).await);
	ensure!(r == [Val::Bytes(vec![])], "reverse empty {r:?}");
	// A `Val::List` of `u8`s is still accepted.
	let r = ok!(rt.call(id, blob, "sum", &[Val::List(vec![Val::U8(200), Val::U8(100)])]).await);
	ensure!(r == [Val::U32(300)], "sum {r:?}");
	let r = ok!(rt.call(id, blob, "via-host", &[Val::Bytes(vec![1, 2, 255])]).await);
	ensure!(r == [Val::Bytes(vec![2, 3, 0])], "via-host {r:?}");
	let xs = Val::List(vec![Val::Bytes(vec![1]), Val::Bytes(vec![1, 2, 3]), Val::Bytes(vec![])]);
	let r = ok!(rt.call(id, blob, "longest", &[xs]).await);
	ensure!(r == [Val::Option(Some(Box::new(Val::Bytes(vec![1, 2, 3]))))], "longest {r:?}");

	let e = bytes_world::test::fixtures::blob::Exports::from(id);
	let r = ok!(e.reverse(&mut rt, vec![1, 2, 3]).await);
	ensure!(r == vec![3, 2, 1], "typed reverse {r:?}");
	let r = ok!(e.longest(&mut rt, vec![vec![], vec![9, 9]]).await);
	ensure!(r == Some(vec![9, 9]), "typed longest {r:?}");

	// Mistyped arguments are rejected before entering the component, which keeps working.
	let r = rt.call(id, blob, "sum", &[Val::List(vec![Val::U32(1)])]).await;
	ensure!(matches!(r, Err(Error::Type(_))), "sum of u32s {r:?}");
	let r = rt.call(id, blob, "sum", &[Val::U32(1)]).await;
	ensure!(matches!(r, Err(Error::Type(_))), "sum of a u32 {r:?}");
	let r = ok!(rt.call(id, blob, "sum", &[Val::Bytes(vec![7])]).await);
	ensure!(r == [Val::U32(7)], "sum after a type error {r:?}");

	// A host function may return a `Val::List` of `u8`s; a wrong result is a host-side
	// type error.
	let mut rt = runtime(false);
	rt.host_func("test:fixtures/blob-host@0.1.0", "transform", |args| match args {
		[Val::Bytes(b)] if b.is_empty() => Ok(vec![Val::U32(0)]),
		[Val::Bytes(b)] => Ok(vec![Val::List(b.iter().map(|&x| Val::U8(x)).collect())]),
		other => Err(format!("transform got {other:?}")),
	})
	.unwrap();
	let id = ok!(rt.load("bytes", &f["bytes"]).await);
	let r = ok!(rt.call(id, blob, "via-host", &[Val::Bytes(vec![4, 5])]).await);
	ensure!(r == [Val::Bytes(vec![4, 5])], "via-host list {r:?}");
	let r = rt.call(id, blob, "via-host", &[Val::Bytes(vec![])]).await;
	ensure!(matches!(r, Err(Error::Type(_))), "via-host wrong result {r:?}");
	Ok(())
}

async fn live_count(rt: &mut Runtime, p: crosscomponent::ComponentId) -> std::result::Result<u32, String> {
	match rt.call(p, "test:fixtures/counters", "live", &[]).await.as_deref() {
		Ok([Val::U32(n)]) => Ok(*n),
		other => Err(format!("live: {other:?}")),
	}
}

/// Runs every scenario that works on the current target.
pub async fn run_all(f: &Fixtures) -> Vec<(&'static str, Result)> {
	vec![
		("wasi_command", wasi_command(f).await),
		("host_interface_and_values", host_interface_and_values(f).await),
		("components_link_and_unload", components_link_and_unload(f).await),
		("unresolved_import", unresolved_import(f).await),
		("host_errors_propagate", host_errors_propagate(f).await),
		("wrong_argument_types", wrong_argument_types(f).await),
		("fuel_stops_runaway_guest", fuel_stops_runaway_guest(f).await),
		("memory_limit", memory_limit(f).await),
		("resources_between_components", resources_between_components(f).await),
		("resources_through_a_relay", resources_through_a_relay(f).await),
		("host_resources", host_resources(f).await),
		("typed_bindings", typed_bindings(f).await),
		("component_resources_as_vals", component_resources_as_vals(f).await),
		("same_component_twice", same_component_twice(f).await),
		("top_level_functions", top_level_functions(f).await),
		("inspect_and_permissions", inspect_and_permissions(f).await),
		("load_order_and_reload", load_order_and_reload(f).await),
		("timeout", timeout(f).await),
		("component_resources_in_host_functions", component_resources_in_host_functions(f).await),
		("host_function_caller", host_function_caller(f).await),
		("async_host_functions", async_host_functions(f).await),
		("nested_calls", nested_calls(f).await),
		("bytes", bytes(f).await),
	]
}
