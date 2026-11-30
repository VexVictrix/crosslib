//! Browser entry point for the shared scenarios.

#[path = "../../tests/scenarios/mod.rs"]
mod scenarios;

use crosscomponent::Val;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = "
export function hasGc() { return typeof globalThis.gc === 'function'; }
export function collect() { globalThis.gc(); return new Promise((r) => setTimeout(r, 20)); }
")]
extern "C" {
	#[wasm_bindgen(js_name = hasGc)]
	fn has_gc() -> bool;
	async fn collect();
}

/// Browser only: entities held by an unloaded component are dropped in the host once the
/// garbage collector has run (needs Chromium's --js-flags=--expose-gc).
async fn host_resources_collected(f: &scenarios::Fixtures) -> Result<(), String> {
	if !has_gc() {
		return Err("run Chromium with --js-flags=--expose-gc".into());
	}
	let (mut rt, world, _) = scenarios::game_runtime();
	let m = rt.load("host-mod", &f["host_mod"]).await.map_err(|e| e.to_string())?;
	rt.call(m, "test:fixtures/keeper", "keep", &[Val::U32(3)]).await.map_err(|e| e.to_string())?;
	let count = || world.lock().unwrap().1.len();
	if count() != 3 {
		return Err(format!("kept {}", count()));
	}
	rt.unload(m).map_err(|e| e.to_string())?;
	for _ in 0..50 {
		collect().await;
		if count() == 0 {
			let bad = world.lock().unwrap().2;
			return if bad == 0 { Ok(()) } else { Err(format!("{bad} drops of entities that didn't exist")) };
		}
	}
	Err(format!("{} entities still alive after unloading and collecting", count()))
}

/// Fetches the fixtures from `fixtures_url` (a directory URL ending in `/`), points WASI at
/// `shim_url`, runs every scenario, and returns one line per scenario: `ok name` or
/// `FAIL name: message`.
/// Where generated bindings import jco's runtime from (`None`: bundled).
#[wasm_bindgen]
pub fn set_jco_runtime_url(url: Option<String>) {
	crosscomponent::set_jco_runtime_url(url.as_deref());
}

/// Browser only: a component loaded earlier comes back from IndexedDB once the in-memory
/// cache is gone (as in a new page visit), and is transpiled again when the persistent
/// cache is off.
#[cfg(feature = "transpiler")]
async fn persistent_transpile_cache(f: &scenarios::Fixtures) -> Result<(), String> {
	use crosscomponent::{Config, Runtime, __clear_memory_cache as clear, __transpile_stats as stats};
	async fn load(f: &scenarios::Fixtures) -> Result<(), String> {
		let mut rt = Runtime::new(Config::default()).unwrap();
		rt.host_func("test:fixtures/log", "log", |_| Ok(vec![])).unwrap();
		let id = rt.load("provider", &f["provider"]).await.map_err(|e| e.to_string())?;
		let out = rt.call(id, "test:fixtures/math", "add", &[Val::U32(2), Val::U32(3)]).await.map_err(|e| e.to_string())?;
		if out == [Val::U32(5)] { Ok(()) } else { Err(format!("add {out:?}")) }
	}
	load(f).await?; // in IndexedDB from here on, whichever way it was loaded
	clear();
	let [_, disk, fresh] = stats();
	load(f).await?;
	let [_, disk2, fresh2] = stats();
	if (disk2, fresh2) != (disk + 1, fresh) {
		return Err(format!("expected a load from IndexedDB: {:?} -> {:?}", (disk, fresh), (disk2, fresh2)));
	}
	crosscomponent::set_persistent_cache(false);
	clear();
	let result = load(f).await;
	crosscomponent::set_persistent_cache(true);
	result?;
	let [_, disk3, fresh3] = stats();
	if (disk3, fresh3) != (disk2, fresh2 + 1) {
		return Err(format!("expected a transpile with the cache off: {:?} -> {:?}", (disk2, fresh2), (disk3, fresh3)));
	}
	Ok(())
}

/// Times loading the provider fixture (first load, then the average of 9 more) and calls
/// into it (average of 2000 `add`s and 2000 `greet`s).
#[wasm_bindgen]
pub async fn bench(fixtures_url: String, shim_url: String) -> String {
	use crosscomponent::{Config, Runtime};
	crosscomponent::set_wasi_shim_url(&shim_url);
	let now = js_sys::Date::now;
	let bytes = crossfetch::fetch(&format!("{fixtures_url}provider.wasm")).await.unwrap();
	let mut loads = Vec::new();
	let mut rt = None;
	for _ in 0..10 {
		let mut r = Runtime::new(Config::default()).unwrap();
		r.host_func("test:fixtures/log", "log", |_| Ok(vec![])).unwrap();
		let t = now();
		let id = r.load("provider", &bytes).await.unwrap();
		loads.push(now() - t);
		rt = Some((r, id));
	}
	let (mut rt, id) = rt.unwrap();
	let math = "test:fixtures/math";
	let t = now();
	for i in 0..2000u32 {
		rt.call(id, math, "add", &[Val::U32(i), Val::U32(1)]).await.unwrap();
	}
	let add = (now() - t) / 2000.0 * 1000.0;
	let t = now();
	for _ in 0..2000 {
		rt.call(id, math, "greet", &[Val::from("bench")]).await.unwrap();
	}
	let greet = (now() - t) / 2000.0 * 1000.0;
	let rest = loads[1..].iter().sum::<f64>() / 9.0;
	format!("load: first {:.1} ms, then {rest:.1} ms; call: add {add:.1} µs, greet {greet:.1} µs", loads[0])
}

/// Both forms in one runtime: a pre-transpiled provider linked to a consumer that is
/// transpiled in the browser.
#[cfg(feature = "transpiler")]
async fn pretranspiled_alongside(f: &scenarios::Fixtures, pre: &scenarios::Fixtures) -> Result<(), String> {
	use crosscomponent::{Config, Runtime};
	let mut rt = Runtime::new(Config::default()).unwrap();
	rt.host_func("test:fixtures/log", "log", |_| Ok(vec![])).unwrap();
	rt.load("provider", &pre["provider"]).await.map_err(|e| e.to_string())?;
	let c = rt.load("consumer", &f["consumer"]).await.map_err(|e| e.to_string())?;
	let out = rt.call(c, "test:fixtures/app", "run", &[]).await.map_err(|e| e.to_string())?;
	match out.as_slice() {
		[Val::String(s)] if s.starts_with("42 ") => Ok(()),
		other => Err(format!("run {other:?}")),
	}
}

/// Without the transpiler, a component that isn't pre-transpiled is refused, saying why.
#[cfg(not(feature = "transpiler"))]
async fn components_need_the_transpiler(f: &scenarios::Fixtures) -> Result<(), String> {
	use crosscomponent::{Config, Error, Runtime};
	let mut rt = Runtime::new(Config::default()).unwrap();
	match rt.load("hello", &f["hello"]).await {
		Err(Error::Unsupported(m)) if m.contains("transpiler") => Ok(()),
		other => Err(format!("load {:?}", other.map(|_| ()))),
	}
}

async fn fetch_fixtures(url: &str) -> Result<scenarios::Fixtures, String> {
	let mut fixtures = scenarios::Fixtures::new();
	for &name in scenarios::FIXTURES {
		let bytes = crossfetch::fetch(&format!("{url}{name}.wasm")).await.map_err(|e| format!("FAIL fetch {name}: {e}"))?;
		fixtures.insert(name, bytes);
	}
	Ok(fixtures)
}

/// Fetches the fixtures from `fixtures_url` and their pre-transpiled forms from
/// `pretranspiled_url` (directory URLs ending in `/`), points WASI at `shim_url`, runs
/// every scenario, and returns one line per scenario: `ok name` or `FAIL name: message`.
/// Without the transpiler (the lean build), the scenarios run on the pre-transpiled forms.
#[wasm_bindgen]
pub async fn run_tests(fixtures_url: String, pretranspiled_url: String, shim_url: String) -> String {
	crosscomponent::set_wasi_shim_url(&shim_url);
	let (fixtures, pre) = match (fetch_fixtures(&fixtures_url).await, fetch_fixtures(&pretranspiled_url).await) {
		(Ok(f), Ok(p)) => (f, p),
		(Err(e), _) | (_, Err(e)) => return e,
	};
	let mut report = String::new();
	#[cfg(feature = "transpiler")]
	let results = {
		let mut results = scenarios::run_all(&fixtures).await;
		results.push(("host_resources_collected", host_resources_collected(&fixtures).await));
		results.push(("persistent_transpile_cache", persistent_transpile_cache(&fixtures).await));
		results.push(("pretranspiled_alongside", pretranspiled_alongside(&fixtures, &pre).await));
		results
	};
	#[cfg(not(feature = "transpiler"))]
	let results = {
		let mut results = scenarios::run_all(&pre).await;
		results.push(("host_resources_collected", host_resources_collected(&pre).await));
		results.push(("components_need_the_transpiler", components_need_the_transpiler(&fixtures).await));
		results
	};
	let form = if cfg!(feature = "transpiler") { "" } else { " (pre-transpiled)" };
	for (name, result) in results {
		match result {
			Ok(()) => report += &format!("ok {name}{form}\n"),
			Err(e) => report += &format!("FAIL {name}{form}: {e}\n"),
		}
	}
	report
}
