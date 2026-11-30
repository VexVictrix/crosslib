//! Transpiling a component to JavaScript and core modules with js-component-bindgen (the
//! Rust core of jco): in browsers when a component is loaded (feature `transpiler`), and
//! ahead of time in crosscomponent-pretranspile, which includes this file.

use crate::Error;
use js_component_bindgen::{InstantiationMode, TranspileConfig, TranspileOpts, transpile_with_config};

/// The generated JavaScript, its import keys, and the core modules by file name.
pub(crate) type Parts = (String, Vec<String>, Vec<(String, Vec<u8>)>);

/// Transpiles `bytes`: the generated JS (fixed up, see `jsfix`), its import keys, and the
/// core modules.
pub(crate) fn transpile_now(name: &str, bytes: &[u8], runtime: Option<String>) -> Result<Parts, Error> {
	let opts = TranspileOpts {
		name: "guest".into(),
		instantiation_mode: Some(InstantiationMode::Async),
		no_typescript: true,
		nodejs_compat_disabled: true,
		base64_cutoff: 0,
		..Default::default()
	};
	// The fast path skips per-call task bookkeeping where nothing can observe it.
	let mut cfg = TranspileConfig::builder().opts(opts).perf_sync_fast_path(true).build();
	if runtime.is_some() {
		cfg.cm_runtime_sync_imports = Some(true);
	}
	cfg.cm_runtime_es_module = runtime;
	let out = transpile_with_config(bytes, cfg).map_err(|e| Error::Invalid(format!("{name}: {e:#}")))?;
	let js = out
		.files
		.iter()
		.find(|(n, _)| n.ends_with(".js"))
		.ok_or_else(|| Error::Invalid(format!("{name}: transpiling produced no JavaScript")))?;
	let source = crate::jsfix::fix_loop_closures(&String::from_utf8_lossy(&js.1));
	let core = out.files.into_iter().filter(|(n, _)| n.ends_with(".wasm")).collect();
	Ok((source, out.imports, core))
}

