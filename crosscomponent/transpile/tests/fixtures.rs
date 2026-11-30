//! Pre-transpiles crosscomponent's test fixtures (built by its tests, or with
//! `cargo build --release --target wasm32-wasip2` in crosscomponent/fixtures), and checks
//! that crosscomponent reads the result.

use crosscomponent::{Config, Error, Runtime, inspect};
use crosscomponent_transpile::pretranspile;
use std::path::PathBuf;

fn fixtures() -> Vec<(String, Vec<u8>)> {
	let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/target/wasm32-wasip2/release");
	let mut out: Vec<_> = std::fs::read_dir(&dir)
		.unwrap_or_else(|e| panic!("{}: {e} (build the fixtures first)", dir.display()))
		.filter_map(|e| e.ok().map(|e| e.path()))
		.filter(|p| p.extension().is_some_and(|x| x == "wasm"))
		.map(|p| (p.file_stem().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()))
		.collect();
	out.sort();
	assert!(out.len() >= 10, "only {} fixtures in {}", out.len(), dir.display());
	out
}

#[test]
fn same_interface_as_the_component() {
	for (name, bytes) in fixtures() {
		let pre = pretranspile(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
		assert_eq!(inspect(&pre).unwrap(), inspect(&bytes).unwrap(), "{name}");
		assert!(matches!(pretranspile(&pre), Err(crosscomponent_transpile::Error::Invalid(_))), "{name}: twice");
	}
}

#[test]
fn rejected_natively() {
	let (_, bytes) = fixtures().into_iter().find(|(n, _)| n == "provider").unwrap();
	let pre = pretranspile(&bytes).unwrap();
	let mut rt = Runtime::new(Config::default()).unwrap();
	let r = futures_lite::future::block_on(rt.load("provider", &pre));
	assert!(matches!(&r, Err(Error::Invalid(m)) if m.contains("pre-transpiled")), "{r:?}");
}

/// Damaged or other-version input is refused, not misread.
#[test]
fn damaged_or_other_version() {
	let (_, bytes) = fixtures().into_iter().find(|(n, _)| n == "provider").unwrap();
	let pre = pretranspile(&bytes).unwrap();
	for n in [0, 3, 4, 7, 8, 20, pre.len() / 2, pre.len() - 1] {
		assert!(inspect(&pre[..n]).is_err(), "truncated at {n}");
	}
	let mut extra = pre.clone();
	extra.push(0);
	assert!(inspect(&extra).is_err(), "trailing byte");
	let mut other = pre;
	other[4..8].copy_from_slice(&(crosscomponent_transpile::VERSION + 1).to_le_bytes());
	let r = inspect(&other);
	assert!(matches!(&r, Err(Error::Invalid(m)) if m.contains("again")), "{r:?}");
}

#[test]
fn bad_input() {
	assert!(matches!(pretranspile(b"not wasm"), Err(crosscomponent_transpile::Error::Invalid(_))));
}
