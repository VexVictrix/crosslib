//! Browser entry point for the shared scenarios.

#[path = "../../tests/scenarios/mod.rs"]
mod scenarios;

use wasm_bindgen::prelude::*;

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
	for (name, result) in scenarios::run_all(&fixtures).await {
		match result {
			Ok(()) => report += &format!("ok {name}\n"),
			Err(e) => report += &format!("FAIL {name}: {e}\n"),
		}
	}
	report
}
