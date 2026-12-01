//! Runs tests/scenarios against the native backend. The guest components in `fixtures/` are
//! built on first use (needs `rustup target add wasm32-wasip2`).

mod scenarios;

use futures_lite::future::block_on;
use scenarios::{FIXTURES, Fixtures};
use std::{path::PathBuf, process::Command, sync::OnceLock};

fn fixtures() -> &'static Fixtures {
	static FIXTURES_: OnceLock<Fixtures> = OnceLock::new();
	FIXTURES_.get_or_init(|| {
		let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
		let status = Command::new(env!("CARGO"))
			.args(["build", "--release", "--target", "wasm32-wasip2"])
			.current_dir(&root)
			.env_remove("RUSTFLAGS")
			.env_remove("CARGO_ENCODED_RUSTFLAGS")
			.status()
			.expect("run cargo");
		assert!(status.success(), "building fixtures failed (rustup target add wasm32-wasip2?)");
		let dir = root.join("target/wasm32-wasip2/release");
		FIXTURES.iter().map(|&n| (n, std::fs::read(dir.join(format!("{n}.wasm"))).unwrap())).collect()
	})
}

macro_rules! scenario_tests {
	($($name:ident),*) => {$(
		#[test]
		fn $name() {
			if let Err(e) = block_on(scenarios::$name(fixtures())) {
				panic!("{e}");
			}
		}
	)*};
}

scenario_tests!(
	wasi_command,
	host_interface_and_values,
	components_link_and_unload,
	unresolved_import,
	host_errors_propagate,
	wrong_argument_types,
	fuel_stops_runaway_guest,
	memory_limit,
	resources_between_components,
	resources_through_a_relay,
	host_resources,
	typed_bindings,
	component_resources_as_vals,
	same_component_twice,
	top_level_functions,
	inspect_and_permissions,
	load_order_and_reload,
	timeout,
	component_resources_in_host_functions,
	host_function_caller,
	async_host_functions,
	nested_calls,
	bytes
);

/// Keeps `run_all` (used by the browser tests) compiling and in sync.
#[test]
fn run_all_matches() {
	let results = block_on(scenarios::run_all(fixtures()));
	assert_eq!(results.len(), 23);
	for (name, r) in results {
		assert!(r.is_ok(), "{name}: {r:?}");
	}
}
