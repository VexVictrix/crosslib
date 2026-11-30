//! Transpiles WebAssembly components to JavaScript and core modules for crosscomponent in
//! browsers, with js-component-bindgen (the Rust core of jco).
//!
//! crosscomponent uses this crate itself to transpile components as they are loaded in a
//! browser (its `transpiler` feature, on by default), and that is most of its size there.
//! Run [`pretranspile`] in a build step instead and ship its output: crosscomponent's
//! `load`, `inspect` and the rest take it in place of the component, and the browser build
//! can leave the transpiler out (`default-features = false`). Natively, load the component
//! itself: crosscomponent refuses pre-transpiled ones there.
//!
//! The command-line tool does the same as [`pretranspile`]:
//!
//! ```sh
//! cargo install crosscomponent-transpile
//! crosscomponent-transpile in.wasm out.ccj
//! ```

mod jsfix;

use std::fmt;
use wit_parser::decoding::{DecodedWasm, decode};

/// The format of pre-transpiled components, and the version of the transpiled output.
/// crosscomponent reads only this version (its `pretranspiled::VERSION`, which must match),
/// and keys its IndexedDB cache with it. Bump it when the format, the transpile options or
/// `jsfix` change.
pub const VERSION: u32 = 1;

/// Starts every pre-transpiled component. A component starts with `\0asm` instead.
const MAGIC: &[u8; 4] = b"\0ccj";

/// Why transpiling failed.
#[derive(Debug)]
pub enum Error {
	/// The bytes aren't a component (or are already pre-transpiled).
	Invalid(String),
	/// The transpiler rejected the component.
	Transpile(String),
}

impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Error::Invalid(m) => write!(f, "invalid component: {m}"),
			Error::Transpile(m) => write!(f, "transpiling failed: {m}"),
		}
	}
}

impl std::error::Error for Error {}

/// A transpiled component: the generated JavaScript module, the import keys it looks up,
/// and its core modules by file name.
#[doc(hidden)]
pub type Parts = (String, Vec<String>, Vec<(String, Vec<u8>)>);

/// Transpiles `bytes` as crosscomponent loads it: instantiated asynchronously, core modules
/// as separate files, the fast path on, and the generated JS fixed up (see `jsfix`). With
/// `runtime`, the code imports jco's runtime from that URL instead of bundling it. For
/// crosscomponent's browser backend.
///
/// `async_imports` names imported functions that return promises (`iface#func`, `iface`
/// being the import's name, or a bare name for a function imported at the top level). With
/// any, the component is transpiled for JSPI: the guest suspends while such an import's
/// promise is pending, and *every* export returns a promise. (jco works out which exports
/// can suspend, but doesn't report it, and a consumer must know before it is transpiled.)
#[doc(hidden)]
pub fn transpile(bytes: &[u8], runtime: Option<String>, async_imports: &[String]) -> Result<Parts, Error> {
	use js_component_bindgen::{AsyncMode, InstantiationMode, TranspileConfig, TranspileOpts, transpile_with_config};
	let async_mode = (!async_imports.is_empty()).then(|| AsyncMode::JavaScriptPromiseIntegration {
		imports: async_imports.to_vec(),
		exports: vec!["*".into()],
	});
	let opts = TranspileOpts {
		name: "guest".into(),
		instantiation_mode: Some(InstantiationMode::Async),
		no_typescript: true,
		nodejs_compat_disabled: true,
		base64_cutoff: 0,
		async_mode,
		..Default::default()
	};
	// The fast path skips per-call task bookkeeping where nothing can observe it.
	let mut cfg = TranspileConfig::builder().opts(opts).perf_sync_fast_path(true).build();
	if runtime.is_some() {
		cfg.cm_runtime_sync_imports = Some(true);
	}
	cfg.cm_runtime_es_module = runtime;
	let out = transpile_with_config(bytes, cfg).map_err(|e| Error::Transpile(format!("{e:#}")))?;
	let js = out
		.files
		.iter()
		.find(|(n, _)| n.ends_with(".js"))
		.ok_or_else(|| Error::Transpile("no JavaScript was generated".into()))?;
	let source = jsfix::fix_loop_closures(&String::from_utf8_lossy(&js.1));
	let core = out.files.into_iter().filter(|(n, _)| n.ends_with(".wasm")).collect();
	Ok((source, out.imports, core))
}

/// Transpiles a component ahead of time, for crosscomponent in browsers.
///
/// The result holds the generated JavaScript, the component's core modules and its WIT.
/// It carries its own copy of jco's runtime (`crosscomponent::set_jco_runtime_url` doesn't
/// apply to it). Load it with a crosscomponent whose transpiler is this version: another
/// may refuse it and ask for it to be made again.
///
/// The format: `MAGIC`, [`VERSION`] (`u32`), then length-prefixed fields (`u32` little
/// endian lengths): the component's WIT world's name, its WIT encoded as a WIT package, the
/// generated JavaScript, the import keys and the core modules (name, bytes). Lists are a
/// `u32` count followed by their items.
pub fn pretranspile(bytes: &[u8]) -> Result<Vec<u8>, Error> {
	if bytes.starts_with(MAGIC) {
		return Err(Error::Invalid("already pre-transpiled".into()));
	}
	let (resolve, world) = match decode(bytes).map_err(|e| Error::Invalid(format!("{e:#}")))? {
		DecodedWasm::Component(resolve, world) => (resolve, world),
		DecodedWasm::WitPackage(..) => return Err(Error::Invalid("a WIT package, not a component".into())),
	};
	let w = &resolve.worlds[world];
	let pkg = w.package.ok_or_else(|| Error::Invalid("the component's world has no package".into()))?;
	let wit = wit_component::encode(&resolve, pkg).map_err(|e| Error::Invalid(format!("encoding its WIT: {e:#}")))?;
	let (source, imports, core) = transpile(bytes, None, &[])?;

	let mut out = MAGIC.to_vec();
	out.extend(VERSION.to_le_bytes());
	let field = |out: &mut Vec<u8>, b: &[u8]| {
		out.extend((b.len() as u32).to_le_bytes());
		out.extend(b);
	};
	field(&mut out, w.name.as_bytes());
	field(&mut out, &wit);
	field(&mut out, source.as_bytes());
	out.extend((imports.len() as u32).to_le_bytes());
	for i in &imports {
		field(&mut out, i.as_bytes());
	}
	out.extend((core.len() as u32).to_le_bytes());
	for (name, bytes) in &core {
		field(&mut out, name.as_bytes());
		field(&mut out, bytes);
	}
	Ok(out)
}
