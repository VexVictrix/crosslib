//! Load WebAssembly components and link them to each other at runtime, with one API on
//! native platforms and in the browser.
//!
//! A [`Runtime`] holds loaded components. When a component is loaded, each interface it
//! imports is satisfied by WASI, by a host interface defined with [`Runtime::host_func`], or by
//! a component loaded earlier that exports it. Components are untrusted: each runs in its own
//! sandbox with no filesystem, network or environment unless [`Config`] grants it, and with
//! optional fuel and memory limits.
//!
//! In browsers, components are transpiled to JavaScript when they're loaded (feature
//! `transpiler`, on by default). Hosts can instead ship components pre-transpiled with the
//! `crosscomponent-transpile` crate and leave the transpiler out.
//!
//! See `DESIGN.md` for the backends and their trade-offs.

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[path = "native.rs"]
mod backend;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[path = "web.rs"]
mod backend;

#[cfg_attr(not(all(target_family = "wasm", target_os = "unknown")), allow(dead_code))]
mod limits;
mod inspect;
mod name;
mod pretranspiled;

pub mod typed;
mod val;

pub use inspect::{ComponentInfo, inspect};
pub use name::InterfaceName;
pub use val::{Resource, ResourceType, Val};
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub use backend::JsHandles;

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

use std::{cell::RefCell, collections::BTreeMap, fmt, marker::PhantomData, rc::Rc, sync::Arc};

/// Identifies a component loaded into a [`Runtime`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComponentId(u64);

impl ComponentId {
	/// The id as a number (as the JS SDK exposes it).
	pub fn index(self) -> u64 {
		self.0
	}

	/// The id with this number.
	pub fn from_index(index: u64) -> Self {
		ComponentId(index)
	}
}

impl fmt::Display for ComponentId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "#{}", self.0)
	}
}

/// A host function: takes the guest's arguments and returns its results.
pub type HostFn = Arc<dyn Fn(&[Val]) -> Result<Vec<Val>, String> + Send + Sync>;

/// A host function that is also told which component called it.
pub type CallerHostFn = Arc<dyn Fn(ComponentId, &[Val]) -> Result<Vec<Val>, String> + Send + Sync>;

/// What an async host function returns.
pub type HostFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<Val>, String>>>>;

/// An async host function, told which component called it.
pub type AsyncHostFn = Arc<dyn Fn(ComponentId, Vec<Val>) -> HostFuture + Send + Sync>;

/// A host function defined in Rust.
#[derive(Clone)]
pub(crate) enum HostFunc {
	Sync(CallerHostFn),
	Async(AsyncHostFn),
}

#[cfg_attr(not(all(target_family = "wasm", target_os = "unknown")), allow(dead_code))]
impl HostFunc {
	pub(crate) fn is_async(&self) -> bool {
		matches!(self, HostFunc::Async(_))
	}
}

/// A JavaScript host function (JS SDK), and whether it takes the caller's id first.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[derive(Clone)]
pub(crate) struct JsHostFn {
	pub(crate) f: js_sys::Function,
	pub(crate) with_caller: bool,
	/// Returns a promise, which the guest waits for (JSPI).
	pub(crate) is_async: bool,
}

/// Called with a host resource's `rep` when a component drops its last owned handle.
pub(crate) type DropFn = Arc<dyn Fn(u32) + Send + Sync>;

/// Everything the host defines for components: functions and resource types, by interface.
#[derive(Default)]
pub(crate) struct HostDefs {
	funcs: BTreeMap<InterfaceName, BTreeMap<String, HostFunc>>,
	/// Shared with [`typed::Cx`], so typed handles can find their resource types.
	resources: typed::ResourceMap,
	/// Interface -> the name of the component that should provide it (`set_provider`).
	providers: BTreeMap<InterfaceName, String>,
	/// Host functions written in JavaScript (the JS SDK), called with jco's values directly.
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	js_funcs: BTreeMap<InterfaceName, BTreeMap<String, JsHostFn>>,
}

/// One host interface, as seen by an importing component.
pub(crate) struct HostInterface<'a> {
	funcs: Option<&'a BTreeMap<String, HostFunc>>,
	resources: Option<BTreeMap<String, ResourceType>>,
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	js_funcs: Option<&'a BTreeMap<String, JsHostFn>>,
}

impl HostDefs {
	/// The host interface an import named `wanted` resolves to, if any.
	pub(crate) fn interface(&self, wanted: &InterfaceName) -> Option<HostInterface<'_>> {
		let funcs = self.funcs.iter().find(|(n, _)| wanted.accepts(n)).map(|(_, f)| f);
		let resources = self.resources.read().unwrap().iter().find(|(n, _)| wanted.accepts(n)).map(|(_, r)| r.clone());
		#[cfg(all(target_family = "wasm", target_os = "unknown"))]
		{
			let js_funcs = self.js_funcs.iter().find(|(n, _)| wanted.accepts(n)).map(|(_, f)| f);
			(funcs.is_some() || resources.is_some() || js_funcs.is_some())
				.then_some(HostInterface { funcs, resources, js_funcs })
		}
		#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
		(funcs.is_some() || resources.is_some()).then_some(HostInterface { funcs, resources })
	}

	/// The name of the component chosen to provide `wanted`, if one was.
	pub(crate) fn provider(&self, wanted: &InterfaceName) -> Option<&str> {
		self.providers.iter().find(|(n, _)| wanted.accepts(n) || n.accepts(wanted)).map(|(_, p)| p.as_str())
	}
}

impl HostInterface<'_> {
	pub(crate) fn func(&self, name: &str) -> Option<HostFunc> {
		self.funcs?.get(name).cloned()
	}

	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub(crate) fn js_func(&self, name: &str) -> Option<JsHostFn> {
		self.js_funcs?.get(name).cloned()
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
	/// Wall-clock time allowed for each call into the component, including instantiation.
	/// `None` means unlimited. Running out is [`Error::Timeout`]. Natively it also covers
	/// guests that sleep or wait in WASI: a wait that would end past the deadline ends the
	/// call at once. In browsers a guest can't block, and the time is checked every million
	/// or so instructions. Time spent in host functions counts. A synchronous one isn't
	/// interrupted, but a wait for an async one ([`Runtime::host_func_async`]) ends at the
	/// deadline, and the component is then poisoned, as by a trap.
	pub timeout: Option<std::time::Duration>,
	/// What the component may import. `None` allows everything. Otherwise each import must
	/// match a pattern, or loading fails with [`Error::Denied`]:
	///
	/// - `"game:api/world"` an interface (any version; `@1.2.0` allows compatible ones),
	/// - `"wasi:cli/*"` every interface of a package, `"wasi:*"` of a namespace,
	/// - `"log"` a function imported at the top level, `"*"` anything.
	///
	/// WASI interfaces count too, and Rust's standard library imports several
	/// (`wasi:cli/*`, `wasi:io/*`, `wasi:clocks/*`, ...). [`Config::allow_imports`] has the
	/// usual set.
	pub allow_imports: Option<Vec<String>>,
	/// Browsers: whether a guest's WASI sleeps really wait (default `false`: they return at
	/// once, since a synchronous guest can't wait in a page). With `true` the guest suspends
	/// (JSPI) for the sleep while the page goes on, and a sleep that would end past
	/// [`timeout`](Self::timeout)'s deadline ends the call at once with [`Error::Timeout`],
	/// as natively. Like importing an async host function, it makes the component and those
	/// importing from it async (slower calls; see DESIGN.md). Natively sleeps always wait,
	/// so it does nothing there.
	pub blocking_sleeps: bool,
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
			timeout: None,
			allow_imports: None,
			blocking_sleeps: false,
		}
	}
}

impl Config {
	/// The WASI interfaces a typical component built with Rust's standard library imports
	/// (`wasi:cli`, `wasi:io`, `wasi:clocks`, `wasi:random`, `wasi:filesystem`), plus
	/// `extra`. No sockets or HTTP.
	pub fn allow_imports(extra: &[&str]) -> Option<Vec<String>> {
		let wasi = ["wasi:cli/*", "wasi:io/*", "wasi:clocks/*", "wasi:random/*", "wasi:filesystem/*"];
		Some(wasi.iter().chain(extra).map(|s| s.to_string()).collect())
	}

	/// Checks a component's imports against [`allow_imports`](Self::allow_imports).
	fn check_imports(&self, name: &str, info: &ComponentInfo) -> Result<(), Error> {
		let Some(allowed) = &self.allow_imports else { return Ok(()) };
		let interface_ok = |i: &InterfaceName| {
			allowed.iter().any(|p| match p.strip_suffix('*') {
				Some("") => true,
				Some(prefix) => i.base.starts_with(prefix),
				None => InterfaceName::parse(p).is_ok_and(|p| p.base.contains(':') && p.accepts(i)),
			})
		};
		if let Some(i) = info.imports.iter().find(|i| !interface_ok(i)) {
			return Err(Error::Denied { component: name.to_string(), import: i.to_string() });
		}
		let func_ok = |f: &String| allowed.iter().any(|p| p == "*" || p == f);
		if let Some(f) = info.import_funcs.iter().find(|f| !func_ok(f)) {
			return Err(Error::Denied { component: name.to_string(), import: f.clone() });
		}
		Ok(())
	}
}

/// The runtime: loaded components, host interfaces, and the links between them.
///
/// Not `Send` on any target, because in the browser it holds JavaScript objects.
pub struct Runtime {
	/// Shared with [`Caller`]s (through `RUNTIMES`), which call in while a call is suspended.
	inner: Rc<RefCell<backend::Runtime>>,
	/// This runtime's key in `RUNTIMES`.
	key: u64,
	host: HostDefs,
	/// What each component was loaded from, for [`reload`](Runtime::reload).
	sources: BTreeMap<ComponentId, Source>,
	_not_send: PhantomData<*const ()>,
}

#[derive(Clone)]
struct Source {
	name: String,
	bytes: Arc<[u8]>,
	config: Config,
}

impl Runtime {
	/// Creates a runtime. `config` is used by [`load`](Self::load).
	pub fn new(config: Config) -> Result<Self, Error> {
		let inner = Rc::new(RefCell::new(backend::Runtime::new(config)?));
		let key = NEXT_RUNTIME.with(|n| {
			let k = n.get();
			n.set(k + 1);
			k
		});
		RUNTIMES.with(|r| r.borrow_mut().insert(key, Rc::downgrade(&inner)));
		Ok(Self {
			inner,
			key,
			host: HostDefs::default(),
			sources: BTreeMap::new(),
			_not_send: PhantomData,
		})
	}

	/// Defines function `func` of host interface `interface` (`ns:pkg/iface@version`).
	/// Takes effect for components loaded afterwards. Host interfaces win over interfaces
	/// exported by components; interfaces under `wasi:` are always the runtime's own.
	///
	/// A host interface can take and return resources that a component defines, by
	/// `use`-ing the component's interface in WIT (see [`Resource`]). `Val` isn't `Send`, so
	/// keep such resources in a `thread_local`: host functions run on the thread that
	/// called into the runtime.
	pub fn host_func(
		&mut self,
		interface: &str,
		func: &str,
		f: impl Fn(&[Val]) -> Result<Vec<Val>, String> + Send + Sync + 'static,
	) -> Result<&mut Self, Error> {
		self.host_func_with_caller(interface, func, move |_, args| f(args))
	}

	/// Like [`host_func`](Self::host_func), and `f` is also given the [`ComponentId`] of the
	/// component calling it: for routing, permissions, or telling apart several
	/// components that import the same interface. During instantiation the id is the one
	/// the component is about to get, and after [`reload`](Self::reload) it is the same id.
	pub fn host_func_with_caller(
		&mut self,
		interface: &str,
		func: &str,
		f: impl Fn(ComponentId, &[Val]) -> Result<Vec<Val>, String> + Send + Sync + 'static,
	) -> Result<&mut Self, Error> {
		self.define(interface, func, HostFunc::Sync(Arc::new(f)))
	}

	/// Defines an async host function: the guest waits for the future, natively by running
	/// it to completion on the calling thread, in browsers by suspending the guest (JSPI)
	/// while the page goes on. `f` is given the calling component's id and the arguments.
	///
	/// In browsers a component that imports an async function is transpiled for JSPI, and so
	/// are components that import from it (see DESIGN.md): their calls are slower, and they
	/// need a browser with JSPI. Pre-transpiled components can't import async functions.
	///
	/// [`Config::timeout`] covers the wait: when the deadline passes first, the call fails
	/// with [`Error::Timeout`] and the future is dropped (natively) or ignored (in browsers).
	pub fn host_func_async<F, Fut>(&mut self, interface: &str, func: &str, f: F) -> Result<&mut Self, Error>
	where
		F: Fn(ComponentId, Vec<Val>) -> Fut + Send + Sync + 'static,
		Fut: std::future::Future<Output = Result<Vec<Val>, String>> + 'static,
	{
		self.define(interface, func, HostFunc::Async(Arc::new(move |caller, args| Box::pin(f(caller, args)))))
	}

	/// Provides interface `interface` by forwarding each of `funcs` (WIT names, as
	/// [`ComponentInfo::functions`] lists them) to `f(caller, func, args)`, as async host
	/// functions: typically to a component in another runtime, through its [`Caller`], or to
	/// another worker. Values pass through as they are, so `f` can hand them to
	/// [`Caller::call`] and return its results.
	///
	/// Resources don't cross runtimes this way: an interface whose functions take or return
	/// handles needs the consumer's own bookkeeping (see DESIGN.md, Worker isolation).
	///
	/// ```ignore
	/// let funcs = &inspect(&provider_bytes)?.functions["test:fixtures/math@0.1.0"];
	/// let to = other.caller();
	/// rt.forward_interface("test:fixtures/math", funcs, move |_, func, args| async move {
	///     to.call(provider, "test:fixtures/math", &func, &args).await.map_err(|e| e.to_string())
	/// })?;
	/// ```
	pub fn forward_interface<F, Fut>(&mut self, interface: &str, funcs: &[String], f: F) -> Result<&mut Self, Error>
	where
		F: Fn(ComponentId, String, Vec<Val>) -> Fut + Send + Sync + 'static,
		Fut: std::future::Future<Output = Result<Vec<Val>, String>> + 'static,
	{
		let f = Arc::new(f);
		for func in funcs {
			let (f, name) = (f.clone(), func.clone());
			self.host_func_async(interface, func, move |caller, args| f(caller, name.clone(), args))?;
		}
		Ok(self)
	}

	fn define(&mut self, interface: &str, func: &str, f: HostFunc) -> Result<&mut Self, Error> {
		let name = InterfaceName::parse(interface)?;
		self.host.funcs.entry(name).or_default().insert(func.to_string(), f);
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
		let ty = self.inner.borrow_mut().define_resource(Arc::new(drop));
		self.host.resources.write().unwrap().entry(iface).or_default().insert(name.to_string(), ty);
		Ok(ty)
	}

	/// Browser only (for the JS SDK): defines host function `func` of `interface` as a
	/// JavaScript function, called with jco's JavaScript values rather than [`Val`]s:
	/// numbers, `BigInt`s for 64-bit integers, objects with camelCase fields, `{tag, val}`
	/// for variants and results, handle objects for resources. A method's first argument
	/// is the handle. What it throws fails the component's call with [`Error::Host`].
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub fn host_func_js(&mut self, interface: &str, func: &str, f: js_sys::Function) -> Result<&mut Self, Error> {
		let name = InterfaceName::parse(interface)?;
		self.host.js_funcs.entry(name).or_default().insert(func.to_string(), JsHostFn { f, with_caller: false, is_async: false });
		Ok(self)
	}

	/// Browser only (for the JS SDK): [`host_func_js`](Self::host_func_js), with the calling
	/// component's id (a number, [`ComponentId::index`]) passed before the arguments.
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub fn host_func_js_with_caller(&mut self, interface: &str, func: &str, f: js_sys::Function) -> Result<&mut Self, Error> {
		self.host_func_js_opts(interface, func, f, true, false)
	}

	/// Browser only (for the JS SDK): [`host_func_js`](Self::host_func_js) with options:
	/// `with_caller` passes the calling component's id first; `is_async` means `f` returns a
	/// promise, which the guest waits for (see [`host_func_async`](Self::host_func_async)).
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub fn host_func_js_opts(
		&mut self,
		interface: &str,
		func: &str,
		f: js_sys::Function,
		with_caller: bool,
		is_async: bool,
	) -> Result<&mut Self, Error> {
		let name = InterfaceName::parse(interface)?;
		self.host.js_funcs.entry(name).or_default().insert(func.to_string(), JsHostFn { f, with_caller, is_async });
		Ok(self)
	}

	/// Browser only (for the JS SDK): [`host_resource`](Self::host_resource) with a
	/// JavaScript drop callback, called with the `rep`.
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub fn host_resource_js(&mut self, interface: &str, name: &str, drop: js_sys::Function) -> Result<ResourceType, Error> {
		let iface = InterfaceName::parse(interface)?;
		let ty = self.inner.borrow_mut().define_resource_js(drop.into());
		self.host.resources.write().unwrap().entry(iface).or_default().insert(name.to_string(), ty);
		Ok(ty)
	}

	/// Browser only (for the JS SDK): [`call`](Self::call) with jco's JavaScript values (see
	/// [`host_func_js`](Self::host_func_js)). A function returning a WIT `result` gives
	/// `{tag: "ok" | "err", val}`. Resources a component returns are its JavaScript objects,
	/// owned by the caller; they can be passed back to any component that imports the type.
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub async fn call_js(
		&mut self,
		id: ComponentId,
		interface: &str,
		func: &str,
		args: &js_sys::Array,
	) -> Result<wasm_bindgen::JsValue, Error> {
		backend::Runtime::call_js(&self.inner, id, interface, func, args).await
	}

	/// Browser only (for the JS SDK): makes and reads JavaScript handles of host resource
	/// type `ty`.
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub fn js_handles(&self, ty: ResourceType) -> JsHandles {
		self.inner.borrow().js_handles(ty)
	}

	/// The context typed bindings convert values with (see [`typed`]).
	pub fn typed_cx(&self) -> typed::Cx {
		typed::Cx { resources: self.host.resources.clone() }
	}

	/// Loads, links and instantiates a component with the runtime's [`Config`]. Its exported
	/// interfaces become available to components loaded after it. `name` is for messages.
	pub async fn load(&mut self, name: &str, bytes: &[u8]) -> Result<ComponentId, Error> {
		let config = self.inner.borrow().config().clone();
		self.load_with(name, bytes, config).await
	}

	/// Like [`load`](Self::load), with this component's own [`Config`].
	pub async fn load_with(&mut self, name: &str, bytes: &[u8], config: Config) -> Result<ComponentId, Error> {
		self.load_source(Source { name: name.to_string(), bytes: bytes.into(), config }, None).await
	}

	async fn load_source(&mut self, source: Source, id: Option<ComponentId>) -> Result<ComponentId, Error> {
		let Source { name, bytes, config } = &source;
		if config.allow_imports.is_some() {
			config.check_imports(name, &inspect(bytes).map_err(|e| prefix(name, e))?)?;
		}
		let id = load_into(&self.inner, name, bytes, config.clone(), &self.host, id).await?;
		self.sources.insert(id, source);
		Ok(id)
	}

	/// Loads several components, each after the ones it imports from, with the runtime's
	/// [`Config`]. Returns their ids in the order given. If one fails, the ones loaded so far
	/// are unloaded again. See [`load_all_with`](Self::load_all_with).
	pub async fn load_all(&mut self, components: &[(&str, &[u8])]) -> Result<Vec<ComponentId>, Error> {
		let config = self.inner.borrow().config().clone();
		let with: Vec<_> = components.iter().map(|&(n, b)| (n, b, config.clone())).collect();
		self.load_all_with(&with).await
	}

	/// Like [`load_all`](Self::load_all), with a [`Config`] per component.
	///
	/// A component is loaded after the one in the batch that exports an interface it
	/// imports, unless the host provides that interface. If several in the batch export it,
	/// choose one with [`set_provider`](Self::set_provider), or it is [`Error::Ambiguous`].
	/// Import cycles are [`Error::Cycle`].
	pub async fn load_all_with(&mut self, components: &[(&str, &[u8], Config)]) -> Result<Vec<ComponentId>, Error> {
		let infos = components
			.iter()
			.map(|(name, bytes, _)| inspect(bytes).map_err(|e| prefix(name, e)))
			.collect::<Result<Vec<_>, _>>()?;
		// deps[i]: the batch members component i must be loaded after.
		let mut deps: Vec<Vec<usize>> = vec![Vec::new(); components.len()];
		for (i, info) in infos.iter().enumerate() {
			for wanted in info.requires() {
				if self.host.interface(wanted).is_some() {
					continue;
				}
				let mut candidates: Vec<usize> = (0..components.len())
					.filter(|&j| j != i && infos[j].exports.iter().any(|e| wanted.accepts(e)))
					.collect();
				if let Some(p) = self.host.provider(wanted) {
					candidates.retain(|&j| components[j].0 == p);
				}
				match candidates.as_slice() {
					[] => {}
					[j] => deps[i].push(*j),
					_ => {
						return Err(Error::Ambiguous {
							interface: wanted.to_string(),
							providers: candidates.iter().map(|&j| components[j].0.to_string()).collect(),
						});
					}
				}
			}
		}
		// Topological order, keeping the given order where it is free.
		let mut order = Vec::new();
		let mut done = vec![false; components.len()];
		while order.len() < components.len() {
			let next = (0..components.len()).find(|&i| !done[i] && deps[i].iter().all(|&d| done[d]));
			let Some(i) = next else {
				let stuck = (0..components.len()).filter(|&i| !done[i]).map(|i| components[i].0.to_string()).collect();
				return Err(Error::Cycle(stuck));
			};
			done[i] = true;
			order.push(i);
		}
		let mut ids = vec![None; components.len()];
		for &i in &order {
			let (name, bytes, config) = &components[i];
			match self.load_with(name, bytes, config.clone()).await {
				Ok(id) => ids[i] = Some(id),
				Err(e) => {
					for &j in order.iter().rev() {
						if let Some(id) = ids[j] {
							let _ = self.unload_one(id);
						}
					}
					return Err(e);
				}
			}
		}
		Ok(ids.into_iter().map(|id| id.unwrap()).collect())
	}

	/// Makes the component named `provider` provide `interface` to components loaded
	/// afterwards (and in [`load_all`](Self::load_all)), when several export it. `None`
	/// goes back to the default: the most recently loaded. Host interfaces still come first.
	pub fn set_provider(&mut self, interface: &str, provider: Option<&str>) -> Result<(), Error> {
		let name = InterfaceName::parse(interface)?;
		match provider {
			Some(p) => self.host.providers.insert(name, p.to_string()),
			None => self.host.providers.remove(&name),
		};
		Ok(())
	}

	/// Replaces component `id` with `bytes`, keeping its id, name and [`Config`]. The
	/// components that depend on it are loaded again too, so they link to the new version
	/// (their state starts over). If anything fails to load, everything goes back to how it
	/// was and the error is returned.
	pub async fn reload(&mut self, id: ComponentId, bytes: &[u8]) -> Result<(), Error> {
		let old = self.sources.get(&id).cloned().ok_or(Error::NoSuchComponent(id))?;
		let mut affected = Vec::new();
		self.collect_dependents(id, &mut affected)?;
		let saved: Vec<(ComponentId, Source)> = affected.iter().map(|c| (*c, self.sources[c].clone())).collect();
		for &c in &affected {
			self.unload_one(c)?;
		}
		// Load in id order: a component's providers were loaded before it, so have lower ids.
		let mut order = saved.clone();
		order.sort_by_key(|(c, _)| *c);
		let new = Source { bytes: bytes.into(), ..old };
		let mut loaded = Vec::new();
		let mut failure = None;
		for (c, source) in &order {
			let source = if *c == id { new.clone() } else { source.clone() };
			match self.load_source(source, Some(*c)).await {
				Ok(_) => loaded.push(*c),
				Err(e) => {
					failure = Some(e);
					break;
				}
			}
		}
		let Some(e) = failure else { return Ok(()) };
		for c in loaded.into_iter().rev() {
			let _ = self.unload_one(c);
		}
		for (c, source) in order {
			let _ = self.load_source(source, Some(c)).await;
		}
		Err(e)
	}

	/// Calls `func` of the interface `interface` exported by component `id`. `interface`
	/// may omit or loosen the version (`test:fixtures/math` matches `test:fixtures/math@0.1.0`).
	/// An empty `interface` calls a function exported at the top level of the component.
	pub async fn call(&mut self, id: ComponentId, interface: &str, func: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
		backend::Runtime::call(&self.inner, id, interface, func, args).await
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
		let dependents = self.inner.borrow().dependents(id)?;
		if !dependents.is_empty() {
			return Err(Error::InUse { id, dependents });
		}
		self.unload_one(id)
	}

	fn unload_one(&mut self, id: ComponentId) -> Result<(), Error> {
		self.inner.borrow_mut().unload(id)?;
		self.sources.remove(&id);
		Ok(())
	}

	/// Unloads component `id` and everything linked to it, directly or not. Returns the ids
	/// unloaded, dependents first.
	pub fn unload_with_dependents(&mut self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		let mut order = Vec::new();
		self.collect_dependents(id, &mut order)?;
		for &c in &order {
			self.unload_one(c)?;
		}
		Ok(order)
	}

	fn collect_dependents(&self, id: ComponentId, order: &mut Vec<ComponentId>) -> Result<(), Error> {
		let dependents = self.inner.borrow().dependents(id)?;
		for d in dependents {
			self.collect_dependents(d, order)?;
		}
		if !order.contains(&id) {
			order.push(id);
		}
		Ok(())
	}

	/// The loaded components, oldest first.
	pub fn components(&self) -> Vec<ComponentId> {
		self.inner.borrow().components()
	}

	/// The interfaces component `id` exports, with their full names.
	pub fn exports(&self, id: ComponentId) -> Result<Vec<InterfaceName>, Error> {
		self.inner.borrow().exports(id)
	}

	/// The components `id` was linked to when it was loaded.
	pub fn dependencies(&self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		self.inner.borrow().dependencies(id)
	}

	/// Output captured from component `id` with [`Output::Capture`] (empty otherwise).
	pub fn stdout(&self, id: ComponentId) -> Result<String, Error> {
		self.inner.borrow().output(id, false)
	}

	/// Like [`stdout`](Self::stdout), for stderr.
	pub fn stderr(&self, id: ComponentId) -> Result<String, Error> {
		self.inner.borrow().output(id, true)
	}
}

/// Loads into the backend, borrowing it throughout on purpose: a call through a [`Caller`]
/// meanwhile (from a start function's async host function) fails with `Reentrant` instead of
/// seeing a half-loaded runtime.
#[allow(clippy::await_holding_refcell_ref)]
async fn load_into(
	inner: &RefCell<backend::Runtime>,
	name: &str,
	bytes: &[u8],
	config: Config,
	host: &HostDefs,
	id: Option<ComponentId>,
) -> Result<ComponentId, Error> {
	inner.borrow_mut().load(name, bytes, config, host, id).await
}

thread_local! {
	/// The runtimes on this thread, for [`Caller`]s.
	static RUNTIMES: RefCell<BTreeMap<u64, std::rc::Weak<RefCell<backend::Runtime>>>> = RefCell::default();
	static NEXT_RUNTIME: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl Drop for Runtime {
	fn drop(&mut self) {
		let _ = RUNTIMES.try_with(|r| r.borrow_mut().remove(&self.key));
	}
}

impl Runtime {
	/// A handle that calls into this runtime while one of its calls is suspended in an async
	/// host function ([`host_func_async`](Self::host_func_async)): capture it in the host
	/// function and call [`Caller::call`] from its future.
	pub fn caller(&self) -> Caller {
		Caller { key: self.key }
	}
}

/// Calls into a [`Runtime`] while one of its calls is suspended in an async host function
/// (see [`Runtime::caller`]), for example to forward a call to a component in another
/// runtime and back.
///
/// It is just the runtime's key: `Copy`, `Send` and `Sync`, so host functions can capture
/// it. It finds the runtime on the calling thread, where host functions run.
///
/// A call into a component that is on the suspended call's stack (itself waiting) is
/// [`Error::Reentrant`], as is any call while the runtime is busy otherwise, such as
/// loading. Once the runtime is dropped, calls fail with [`Error::Unsupported`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
	key: u64,
}

impl Caller {
	fn runtime(&self) -> Result<Rc<RefCell<backend::Runtime>>, Error> {
		RUNTIMES
			.with(|r| r.borrow().get(&self.key).and_then(|w| w.upgrade()))
			.ok_or_else(|| Error::Unsupported("the runtime is gone, or on another thread".into()))
	}

	/// Like [`Runtime::call`].
	pub async fn call(&self, id: ComponentId, interface: &str, func: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
		let rt = self.runtime()?;
		backend::Runtime::call(&rt, id, interface, func, args).await
	}

	/// Browser only (for the JS SDK): like [`Runtime::call_js`].
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	pub async fn call_js(
		&self,
		id: ComponentId,
		interface: &str,
		func: &str,
		args: &js_sys::Array,
	) -> Result<wasm_bindgen::JsValue, Error> {
		let rt = self.runtime()?;
		backend::Runtime::call_js(&rt, id, interface, func, args).await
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

/// Adds the component's name to an `Invalid` error.
fn prefix(name: &str, e: Error) -> Error {
	match e {
		Error::Invalid(m) => Error::Invalid(format!("{name}: {m}")),
		e => e,
	}
}

/// Why a runtime operation failed.
#[derive(Debug)]
pub enum Error {
	/// The bytes aren't a valid component, or the backend rejected it.
	Invalid(String),
	/// An import of `component` that nothing provides.
	UnresolvedImport { component: String, import: String },
	/// An import of `component` that its [`Config::allow_imports`] doesn't allow.
	Denied { component: String, import: String },
	/// Several components in a [`Runtime::load_all`] batch export `interface`.
	Ambiguous { interface: String, providers: Vec<String> },
	/// These components of a [`Runtime::load_all`] batch import from each other.
	Cycle(Vec<String>),
	/// Something the runtime doesn't support (e.g. futures and streams).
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
	/// The call took longer than [`Config::timeout`].
	Timeout,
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
			Error::Denied { component, import } => write!(f, "{component}: import {import} is not allowed"),
			Error::Ambiguous { interface, providers } => write!(f, "{interface} is exported by several of {providers:?}"),
			Error::Cycle(names) => write!(f, "import cycle among {names:?}"),
			Error::Unsupported(m) => write!(f, "unsupported: {m}"),
			Error::NoSuchComponent(id) => write!(f, "no component {id}"),
			Error::NoSuchExport(m) => write!(f, "no such export: {m}"),
			Error::InUse { id, dependents } => write!(f, "component {id} is used by {dependents:?}"),
			Error::Type(m) => write!(f, "type mismatch: {m}"),
			Error::Trap(m) => write!(f, "guest trapped: {m}"),
			Error::OutOfFuel => write!(f, "guest ran out of fuel"),
			Error::Timeout => write!(f, "guest ran out of time"),
			Error::Reentrant(m) => write!(f, "reentrant call into {m}"),
			Error::Exit(code) => write!(f, "exited with status {code}"),
			Error::Host(m) => write!(f, "host function failed: {m}"),
		}
	}
}

impl std::error::Error for Error {}
