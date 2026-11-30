//! Transpiles WebAssembly components ahead of time, for crosscomponent in browsers.
//!
//! In a browser, `crosscomponent::Runtime::load` transpiles each component to JavaScript
//! when it is loaded, which needs crosscomponent's `transpiler` feature: most of its size
//! there. Run [`pretranspile`] in a build step instead and ship its output: `load`,
//! `inspect` and the rest take it in place of the component, and the browser build can
//! leave the transpiler out (`default-features = false`).
//!
//! Natively, load the component itself: crosscomponent rejects pre-transpiled ones there.
//! The command-line tool does the same as [`pretranspile`]:
//!
//! ```sh
//! cargo run -p crosscomponent-pretranspile -- in.wasm out.ccj
//! ```
//!
//! The transpiling code is crosscomponent's own (this crate includes its source files), so
//! the output is what the browser would have produced.

#[path = "../../src/jsfix.rs"]
#[allow(dead_code)]
mod jsfix;
#[path = "../../src/pretranspiled.rs"]
mod pretranspiled;
#[path = "../../src/transpile.rs"]
mod transpile;

pub use crosscomponent::Error;

/// Transpiles a component for browsers. The result holds the generated JavaScript, the
/// component's core modules and its WIT, and carries its own copy of jco's runtime
/// (`crosscomponent::set_jco_runtime_url` doesn't apply to it). Load it with the same
/// version of crosscomponent: another version may refuse it and ask for it to be made
/// again.
pub fn pretranspile(bytes: &[u8]) -> Result<Vec<u8>, Error> {
	if pretranspiled::is(bytes) {
		return Err(Error::Invalid("already pre-transpiled".into()));
	}
	let (resolve, world) = pretranspiled::world_of(bytes)?;
	let w = &resolve.worlds[world];
	let pkg = w.package.ok_or_else(|| Error::Invalid("the component's world has no package".into()))?;
	let wit = wit_component::encode(&resolve, pkg).map_err(|e| Error::Invalid(format!("encoding its WIT: {e:#}")))?;
	let (source, imports, core) = transpile::transpile_now("component", bytes, None)?;
	Ok(pretranspiled::Pretranspiled { world: w.name.clone(), wit, source, imports, core }.encode())
}
