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
