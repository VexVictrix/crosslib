//! Load WebAssembly components and link them to each other at runtime, with one API on
//! native platforms and in the browser.
//!
//! A [`Runtime`] holds loaded components. When a component is loaded, each interface it
//! imports is satisfied by WASI, by a host interface defined with [`Runtime::host_func`], or by
//! a component loaded earlier that exports it. Components are untrusted: each runs in its own
//! sandbox with no filesystem, network or environment unless [`Config`] grants it, and with
//! optional fuel and memory limits.
//!
//! See `DESIGN.md` for the backends and their trade-offs.

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[path = "native.rs"]
mod backend;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[path = "web.rs"]
mod backend;

#[cfg_attr(not(all(target_family = "wasm", target_os = "unknown")), allow(dead_code))]
mod jsfix;
#[cfg_attr(not(all(target_family = "wasm", target_os = "unknown")), allow(dead_code))]
mod limits;
mod name;
pub mod typed;
mod val;

pub use name::InterfaceName;
pub use val::{Resource, ResourceType, Val};

/// Generates typed Rust bindings from WIT (feature `bindgen`, on by default).
///
/// ```ignore
/// crosscomponent::bindgen!({ path: "wit", world: "my-world" });
/// ```
///
/// `path` is a WIT file or directory, relative to the crate's `Cargo.toml`; `world` can be
/// left out if the package has one world. For every interface of the world, except WASI's
/// imports, it generates a module (`ns::package::interface`) with:
///
/// - **types:** records become structs, variants and enums become enums, flags become
///   structs of `bool`s, and resources become handle structs holding the host's `rep`;
/// - **imported interfaces:** a `Host` trait to implement, and `add_to_runtime(rt, host)`
///   to register it. Functions return `Result<T, String>`; `Err` fails the guest's call
///   with [`Error::Host`]. Resource functions are named `entity_new`, `entity_move_by`,
///   `entity_spawn`, and `entity_drop` is called when a component drops a handle;
/// - **exported interfaces:** an `Exports` struct (`Exports::from(component_id)`) with an
///   `async` method per function, calling [`Runtime::call`], resource functions included
///   (`counter_new`, `counter_increment(rt, &counter)`).
///
/// Borrowed handles are `&Handle` parameters. Handles of resources the host defines are
/// built with `Handle::new(rep)`; those a component defines come from its functions.
#[cfg(feature = "bindgen")]
pub use crosscomponent_macro::bindgen;

use std::{collections::BTreeMap, fmt, marker::PhantomData, sync::Arc};

/// Identifies a component loaded into a [`Runtime`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComponentId(u64);

impl fmt::Display for ComponentId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "#{}", self.0)
	}
}

/// A host function: takes the guest's arguments and returns its results.
pub type HostFn = Arc<dyn Fn(&[Val]) -> Result<Vec<Val>, String> + Send + Sync>;

/// Called with a host resource's `rep` when a component drops its last owned handle.
pub(crate) type DropFn = Arc<dyn Fn(u32) + Send + Sync>;

/// Everything the host defines for components: functions and resource types, by interface.
#[derive(Default)]
pub(crate) struct HostDefs {
	funcs: BTreeMap<InterfaceName, BTreeMap<String, HostFn>>,
	/// Shared with [`typed::Cx`], so typed handles can find their resource types.
	resources: typed::ResourceMap,
}

/// One host interface, as seen by an importing component.
pub(crate) struct HostInterface<'a> {
	funcs: Option<&'a BTreeMap<String, HostFn>>,
	resources: Option<BTreeMap<String, ResourceType>>,
}

impl HostDefs {
	/// The host interface an import named `wanted` resolves to, if any.
	pub(crate) fn interface(&self, wanted: &InterfaceName) -> Option<HostInterface<'_>> {
		let funcs = self.funcs.iter().find(|(n, _)| wanted.accepts(n)).map(|(_, f)| f);
		let resources = self.resources.read().unwrap().iter().find(|(n, _)| wanted.accepts(n)).map(|(_, r)| r.clone());
		(funcs.is_some() || resources.is_some()).then_some(HostInterface { funcs, resources })
	}
}

impl HostInterface<'_> {
	pub(crate) fn func(&self, name: &str) -> Option<HostFn> {
		self.funcs?.get(name).cloned()
	}

	pub(crate) fn resource(&self, name: &str) -> Option<ResourceType> {
		self.resources.as_ref()?.get(name).copied()
	}
}

/// Where a component's stdout or stderr goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Output {
	/// Discarded.
	#[default]
	Discard,
	/// Written to the host's stdout/stderr (the browser console on the web).
	Inherit,
	/// Kept in memory; read it with [`Runtime::stdout`] / [`Runtime::stderr`].
	Capture,
}

/// What a component may do. The default grants nothing: no arguments, environment,
/// filesystem or network; output is discarded, and memory is capped at 64 MiB.
#[derive(Clone, Debug)]
pub struct Config {
	/// `wasi:cli` arguments (the program name is not added for you).
	pub args: Vec<String>,
	/// `wasi:cli` environment variables.
	pub env: Vec<(String, String)>,
	pub stdout: Output,
	pub stderr: Output,
	/// Fuel granted for each call into the component, including instantiation. Roughly one
	/// unit per wasm instruction. `None` means unlimited. In browsers it is enforced by
	/// metering the component's code, per core module (see DESIGN.md).
	pub fuel: Option<u64>,
	/// Maximum bytes of linear memory per memory. `None` means unlimited.
	pub max_memory: Option<usize>,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			args: Vec::new(),
			env: Vec::new(),
			stdout: Output::Discard,
			stderr: Output::Discard,
			fuel: None,
			max_memory: Some(64 << 20),
		}
	}
}

/// The runtime: loaded components, host interfaces, and the links between them.
///
/// Not `Send` on any target, because in the browser it holds JavaScript objects.
pub struct Runtime {
	inner: backend::Runtime,
	host: HostDefs,
	_not_send: PhantomData<*const ()>,
}

impl Runtime {
	/// Creates a runtime. `config` is used by [`load`](Self::load).
	pub fn new(config: Config) -> Result<Self, Error> {
		Ok(Self { inner: backend::Runtime::new(config)?, host: HostDefs::default(), _not_send: PhantomData })
	}

	/// Defines function `func` of host interface `interface` (`ns:pkg/iface@version`).
	/// Takes effect for components loaded afterwards. Host interfaces win over interfaces
	/// exported by components; interfaces under `wasi:` are always the runtime's own.
	pub fn host_func(
		&mut self,
		interface: &str,
		func: &str,
		f: impl Fn(&[Val]) -> Result<Vec<Val>, String> + Send + Sync + 'static,
	) -> Result<&mut Self, Error> {
		let name = InterfaceName::parse(interface)?;
		self.host.funcs.entry(name).or_default().insert(func.to_string(), Arc::new(f));
		Ok(self)
	}

	/// Defines resource type `name` of host interface `interface`. Its functions are
	/// ordinary [`host_func`](Self::host_func)s, named as in WIT: `[constructor]name`,
	/// `[method]name.method` (the first argument is the borrowed `self`) and
	/// `[static]name.function`.
	///
	/// Handles are [`Val::Resource`]s carrying a `rep` the host chooses, typically an id or
	/// an index into its own table: create them with [`ResourceType::own`]. `drop` is called
	/// with the `rep` when a component drops its owned handle, or is unloaded while holding
	/// it (natively at once; in browsers when the garbage collector notices).
	pub fn host_resource(
		&mut self,
		interface: &str,
		name: &str,
		drop: impl Fn(u32) + Send + Sync + 'static,
	) -> Result<ResourceType, Error> {
		let iface = InterfaceName::parse(interface)?;
		let ty = self.inner.define_resource(Arc::new(drop));
		self.host.resources.write().unwrap().entry(iface).or_default().insert(name.to_string(), ty);
		Ok(ty)
	}

	/// The context typed bindings convert values with (see [`typed`]).
	pub fn typed_cx(&self) -> typed::Cx {
		typed::Cx { resources: self.host.resources.clone() }
	}

	/// Loads, links and instantiates a component with the runtime's [`Config`]. Its exported
	/// interfaces become available to components loaded after it. `name` is for messages.
	pub async fn load(&mut self, name: &str, bytes: &[u8]) -> Result<ComponentId, Error> {
		let config = self.inner.config().clone();
		self.load_with(name, bytes, config).await
	}

	/// Like [`load`](Self::load), with this component's own [`Config`].
	pub async fn load_with(&mut self, name: &str, bytes: &[u8], config: Config) -> Result<ComponentId, Error> {
		self.inner.load(name, bytes, config, &self.host).await
	}

	/// Calls `func` of the interface `interface` exported by component `id`. `interface`
	/// may omit or loosen the version (`test:fixtures/math` matches `test:fixtures/math@0.1.0`).
	/// An empty `interface` calls a function exported at the top level of the component.
	pub async fn call(&mut self, id: ComponentId, interface: &str, func: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
		self.inner.call(id, interface, func, args).await
	}

	/// Runs a WASI command (`wasi:cli/run`). `Ok` if it returned success or exited with 0.
	pub async fn run(&mut self, id: ComponentId) -> Result<(), Error> {
		let out = match self.call(id, "wasi:cli/run@0.2.0", "run", &[]).await {
			Err(Error::Exit(0)) => return Ok(()),
			other => other?,
		};
		match out.as_slice() {
			[Val::Result(Ok(_))] => Ok(()),
			[Val::Result(Err(_))] => Err(Error::Exit(1)),
			other => Err(Error::Type(format!("wasi:cli/run returned {other:?}"))),
		}
	}

	/// Unloads component `id`. Fails with [`Error::InUse`] if components linked to it are
	/// still loaded; see [`unload_with_dependents`](Self::unload_with_dependents).
	pub fn unload(&mut self, id: ComponentId) -> Result<(), Error> {
		let dependents = self.inner.dependents(id)?;
		if !dependents.is_empty() {
			return Err(Error::InUse { id, dependents });
		}
		self.inner.unload(id)
	}

	/// Unloads component `id` and everything linked to it, directly or not. Returns the ids
	/// unloaded, dependents first.
	pub fn unload_with_dependents(&mut self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		let mut order = Vec::new();
		self.collect_dependents(id, &mut order)?;
		for &c in &order {
			self.inner.unload(c)?;
		}
		Ok(order)
	}

	fn collect_dependents(&self, id: ComponentId, order: &mut Vec<ComponentId>) -> Result<(), Error> {
		for d in self.inner.dependents(id)? {
			self.collect_dependents(d, order)?;
		}
		if !order.contains(&id) {
			order.push(id);
		}
		Ok(())
	}

	/// The loaded components, oldest first.
	pub fn components(&self) -> Vec<ComponentId> {
		self.inner.components()
	}

	/// The interfaces component `id` exports, with their full names.
	pub fn exports(&self, id: ComponentId) -> Result<Vec<InterfaceName>, Error> {
		self.inner.exports(id)
	}

	/// The components `id` was linked to when it was loaded.
	pub fn dependencies(&self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		self.inner.dependencies(id)
	}

	/// Output captured from component `id` with [`Output::Capture`] (empty otherwise).
	pub fn stdout(&self, id: ComponentId) -> Result<String, Error> {
		self.inner.output(id, false)
	}

	/// Like [`stdout`](Self::stdout), for stderr.
	pub fn stderr(&self, id: ComponentId) -> Result<String, Error> {
		self.inner.output(id, true)
	}
}

/// Sets where the browser backend loads WASI from: the `dist/browser/index.js` of
/// `@bytecodealliance/preview2-shim` 0.32 or newer. Defaults to a pinned jsDelivr URL; set it
/// to a self-hosted copy for offline use or a strict CSP. Does nothing natively.
pub fn set_wasi_shim_url(url: &str) {
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	backend::set_wasi_shim_url(url);
	#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
	let _ = url;
}

/// Browser only: whether transpiled components are also kept in IndexedDB (on by default),
/// so a later page visit loading the same component skips transpiling. Entries are keyed
/// by the component's SHA-256 and this crate's version; the 64 most recently used are
/// kept. If IndexedDB is unavailable, components are simply transpiled. Does nothing
/// natively.
pub fn set_persistent_cache(enabled: bool) {
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	backend::set_persistent_cache(enabled);
	#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
	let _ = enabled;
}

/// For tests: browser loads served `[from memory, from IndexedDB, by transpiling]`.
#[doc(hidden)]
pub fn __transpile_stats() -> [u32; 3] {
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	return backend::transpile_stats();
	#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
	[0; 3]
}

/// For tests: forgets the browser's in-memory transpile cache (IndexedDB is kept).
#[doc(hidden)]
pub fn __clear_memory_cache() {
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	backend::clear_memory_cache();
}

/// Hex SHA-256 of `bytes`: the cache key of a component.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
	use sha2::Digest;
	sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Browser only: makes generated bindings import jco's component-model runtime from `url`
/// instead of carrying their own copy, so every component on the page shares one. `url` is
/// the absolute URL of the `dist/` directory of `@bytecodealliance/jco-cm-runtime` (0.0.3,
/// experimental). Repeat loads get a little faster and the generated JS shrinks; the first
/// load fetches the runtime's files. `None` (the default) bundles the runtime into each
/// component. Takes effect for components loaded afterwards. Does nothing natively.
pub fn set_jco_runtime_url(url: Option<&str>) {
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	backend::set_jco_runtime_url(url);
	#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
	let _ = url;
}

/// Why a runtime operation failed.
#[derive(Debug)]
pub enum Error {
	/// The bytes aren't a valid component, or the backend rejected it.
	Invalid(String),
	/// An import of `component` that nothing provides.
	UnresolvedImport { component: String, import: String },
	/// A feature this prototype doesn't support yet (e.g. resources across components).
	Unsupported(String),
	/// No component with this id.
	NoSuchComponent(ComponentId),
	/// The component has no such export.
	NoSuchExport(String),
	/// Other components are linked to `id`.
	InUse { id: ComponentId, dependents: Vec<ComponentId> },
	/// A value didn't match the expected type.
	Type(String),
	/// The guest trapped. A trapped component can't be called again.
	Trap(String),
	/// The guest used up its fuel.
	OutOfFuel,
	/// The guest called back into a component that is already running.
	Reentrant(String),
	/// A WASI command exited with a non-zero status.
	Exit(i32),
	/// A host function returned an error.
	Host(String),
}

impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Error::Invalid(m) => write!(f, "invalid component: {m}"),
			Error::UnresolvedImport { component, import } => write!(f, "{component}: nothing provides import {import}"),
			Error::Unsupported(m) => write!(f, "unsupported: {m}"),
			Error::NoSuchComponent(id) => write!(f, "no component {id}"),
			Error::NoSuchExport(m) => write!(f, "no such export: {m}"),
			Error::InUse { id, dependents } => write!(f, "component {id} is used by {dependents:?}"),
			Error::Type(m) => write!(f, "type mismatch: {m}"),
			Error::Trap(m) => write!(f, "guest trapped: {m}"),
			Error::OutOfFuel => write!(f, "guest ran out of fuel"),
			Error::Reentrant(m) => write!(f, "reentrant call into {m}"),
			Error::Exit(code) => write!(f, "exited with status {code}"),
			Error::Host(m) => write!(f, "host function failed: {m}"),
		}
	}
}

impl std::error::Error for Error {}
