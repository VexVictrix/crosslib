//! Runs the guest components in `fixtures/` (built on first use; needs the wasm32-wasip2 target).

use crosscomponent::{Config, Error, Output, Runtime, Val};
use futures_lite::future::block_on;
use std::{path::PathBuf, process::Command, sync::OnceLock};

fn fixture(name: &str) -> Vec<u8> {
	static BUILT: OnceLock<PathBuf> = OnceLock::new();
	let dir = BUILT.get_or_init(|| {
		let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
		let status = Command::new(env!("CARGO"))
			.args(["build", "--release", "--target", "wasm32-wasip2"])
			.current_dir(&root)
			.env_remove("RUSTFLAGS")
			.env_remove("CARGO_ENCODED_RUSTFLAGS")
			.status()
			.expect("run cargo");
		assert!(status.success(), "building fixtures failed (rustup target add wasm32-wasip2?)");
		root.join("target/wasm32-wasip2/release")
	});
	std::fs::read(dir.join(format!("{name}.wasm"))).unwrap()
}

fn runtime() -> Runtime {
	Runtime::new(Config { stdout: Output::Capture, stderr: Output::Capture, ..Config::default() }).unwrap()
}

fn with_log(rt: &mut Runtime) {
	rt.host_func("test:fixtures/log@0.1.0", "log", |args| {
		assert!(args[0].as_str().unwrap().starts_with("greeting"));
		Ok(vec![])
	})
	.unwrap();
}

#[test]
fn wasi_command() {
	let mut rt = Runtime::new(Config {
		args: vec!["hello".into(), "a".into(), "b".into()],
		env: vec![("GREETING".into(), "hi".into())],
		stdout: Output::Capture,
		stderr: Output::Capture,
		..Config::default()
	})
	.unwrap();
	let id = block_on(rt.load("hello", &fixture("hello"))).unwrap();
	block_on(rt.run(id)).unwrap();
	assert_eq!(rt.stdout(id).unwrap(), "hello from wasi: a b\n");
	assert_eq!(rt.stderr(id).unwrap(), "GREETING=hi\n");
}

#[test]
fn host_interface_and_values() {
	let mut rt = runtime();
	with_log(&mut rt);
	let p = block_on(rt.load("provider", &fixture("provider"))).unwrap();
	assert_eq!(rt.exports(p).unwrap()[0].to_string(), "test:fixtures/math@0.1.0");

	let call = |rt: &mut Runtime, f, args: &[Val]| block_on(rt.call(p, "test:fixtures/math", f, args)).unwrap();
	assert_eq!(call(&mut rt, "add", &[1u32.into(), 2u32.into()]), [Val::U32(3)]);
	assert_eq!(call(&mut rt, "greet", &["rust".into()]), [Val::from("hello, rust!")]);
	let point = Val::Record(vec![("x".into(), Val::S32(1)), ("y".into(), Val::S32(5))]);
	let moved = call(&mut rt, "translate", &[point, Val::S32(10)]);
	assert_eq!(moved[0].field("x"), Some(&Val::S32(11)));
	let empty = Val::Variant("empty".into(), None);
	assert_eq!(
		call(&mut rt, "area", &[empty]),
		[Val::Result(Err(Some(Box::new("empty shape".into()))))]
	);
}

#[test]
fn components_link_and_unload() {
	let mut rt = runtime();
	with_log(&mut rt);
	let p = block_on(rt.load("provider", &fixture("provider"))).unwrap();
	let c = block_on(rt.load("consumer", &fixture("consumer"))).unwrap();
	assert_eq!(rt.dependencies(c).unwrap(), [p]);

	let out = block_on(rt.call(c, "test:fixtures/app", "run", &[])).unwrap();
	assert_eq!(out, [Val::from("42 hello, consumer! (6, 3) Ok(18) Err(\"empty shape\")")]);

	assert!(matches!(rt.unload(p), Err(Error::InUse { .. })));
	assert_eq!(rt.unload_with_dependents(p).unwrap(), [c, p]);
	assert!(rt.components().is_empty());
}

#[test]
fn unresolved_import() {
	let mut rt = runtime();
	let err = block_on(rt.load("consumer", &fixture("consumer"))).unwrap_err();
	assert!(matches!(err, Error::UnresolvedImport { .. }), "{err}");
	// The provider needs the host's log interface.
	let err = block_on(rt.load("provider", &fixture("provider"))).unwrap_err();
	assert!(matches!(err, Error::UnresolvedImport { .. }), "{err}");
}

#[test]
fn host_errors_propagate() {
	let mut rt = runtime();
	rt.host_func("test:fixtures/log", "log", |_| Err("no logging".into())).unwrap();
	let p = block_on(rt.load("provider", &fixture("provider"))).unwrap();
	let c = block_on(rt.load("consumer", &fixture("consumer"))).unwrap();
	let err = block_on(rt.call(c, "test:fixtures/app", "run", &[])).unwrap_err();
	assert!(matches!(&err, Error::Host(m) if m == "no logging"), "{err}");
	let _ = p;
}

#[test]
fn fuel_stops_runaway_guest() {
	let mut rt = Runtime::new(Config { fuel: Some(10_000_000), ..Config::default() }).unwrap();
	let id = block_on(rt.load("spin", &fixture("spin"))).unwrap();
	let err = block_on(rt.call(id, "test:fixtures/app", "run", &[])).unwrap_err();
	assert!(matches!(err, Error::OutOfFuel), "{err}");
}

#[test]
fn wrong_argument_types() {
	let mut rt = runtime();
	with_log(&mut rt);
	let p = block_on(rt.load("provider", &fixture("provider"))).unwrap();
	let err = block_on(rt.call(p, "test:fixtures/math", "add", &["x".into()])).unwrap_err();
	assert!(matches!(err, Error::Type(_)), "{err}");
	let err = block_on(rt.call(p, "test:fixtures/math", "add", &["x".into(), 1u32.into()])).unwrap_err();
	assert!(matches!(err, Error::Type(_)), "{err}");
	let err = block_on(rt.call(p, "test:fixtures/math", "nope", &[])).unwrap_err();
	assert!(matches!(err, Error::NoSuchExport(_)), "{err}");
}
