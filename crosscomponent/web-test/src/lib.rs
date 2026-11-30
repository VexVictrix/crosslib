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
/// Experimental transpile options (see `crosscomponent::__set_transpile_options`).
#[wasm_bindgen]
pub fn set_transpile_options(fast_path: bool, runtime_url: Option<String>) {
	crosscomponent::__set_transpile_options(fast_path, runtime_url.as_deref());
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

#[wasm_bindgen]
pub async fn run_tests(fixtures_url: String, shim_url: String) -> String {
	crosscomponent::set_wasi_shim_url(&shim_url);
	let mut fixtures = scenarios::Fixtures::new();
	for &name in scenarios::FIXTURES {
		match crossfetch::fetch(&format!("{fixtures_url}{name}.wasm")).await {
			Ok(bytes) => {
				fixtures.insert(name, bytes);
			}
			Err(e) => return format!("FAIL fetch {name}: {e}"),
		}
	}
	let mut report = String::new();
	let mut results = scenarios::run_all(&fixtures).await;
	results.push(("host_resources_collected", host_resources_collected(&fixtures).await));
	for (name, result) in results {
		match result {
			Ok(()) => report += &format!("ok {name}\n"),
			Err(e) => report += &format!("FAIL {name}: {e}\n"),
		}
	}
	report
}
