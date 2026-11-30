//! Scenarios shared by the native tests (tests/native.rs) and the browser tests (web-test/).
//! Each returns `Err(message)` instead of panicking, so one failure doesn't abort a browser run.

use crosscomponent::{Config, Error, Output, Runtime, Val};
use std::collections::HashMap;

/// Fixture name -> component bytes (see fixtures/).
pub type Fixtures = HashMap<&'static str, Vec<u8>>;
pub const FIXTURES: &[&str] = &["hello", "provider", "consumer", "spin", "hog", "counter_provider", "counter_user", "counter_relay", "relay_user"];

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
	]
}
