//! Browser backend: components are transpiled to JavaScript + core modules in-process with
//! js-component-bindgen (the Rust core of jco), or ahead of time with `pretranspile`, then
//! instantiated by the browser. Values are
//! converted between `Val` and jco's JavaScript conventions using the component's WIT,
//! decoded with wit-parser. See DESIGN.md.

use crate::{
	ComponentId, Config, DropFn, Error, HostDefs, HostFunc, HostInterface, JsHostFn, InterfaceName, Output, Resource, ResourceType,
	Val,
	limits::{self, Limits},
};
use crate::pretranspiled::{self, Pretranspiled};
use heck::{ToLowerCamelCase, ToUpperCamelCase};
use js_sys::{Array, BigInt, Function, Map, Object, Promise, Reflect, Uint8Array};
use std::{
	cell::{Cell, RefCell},
	collections::{BTreeMap, HashMap, VecDeque},
	rc::Rc,
};
use wasm_bindgen::{JsCast, prelude::*};
use wit_parser::{
	Function as WitFunc, FunctionKind, Handle, InterfaceId, Resolve, Type, TypeDefKind, TypeId, TypeOwner, WorldId,
	WorldItem, WorldKey,
};

#[wasm_bindgen(module = "/src/web.js")]
extern "C" {
	#[wasm_bindgen(js_name = importSource, catch)]
	async fn import_source(source: &str) -> Result<JsValue, JsValue>;
	#[wasm_bindgen(js_name = importUrl, catch)]
	async fn import_url(url: &str) -> Result<JsValue, JsValue>;
	#[wasm_bindgen(catch)]
	async fn instantiate(module: &JsValue, files: &Map, imports: &Object, state: &Object) -> Result<JsValue, JsValue>;
	#[wasm_bindgen(js_name = wasiImports)]
	fn wasi_imports(
		shim: &JsValue,
		args: Array,
		env: Array,
		stdout_mode: &str,
		stdout_sink: &JsValue,
		stderr_mode: &str,
		stderr_sink: &JsValue,
		state: &Object,
		blocking: bool,
	) -> Object;
	fn variadic(f: &JsValue) -> Function;
	#[wasm_bindgen(js_name = newState)]
	fn new_state(name: &str, fuel: &JsValue, timeout: &JsValue) -> Object;
	#[wasm_bindgen(js_name = registerClasses)]
	fn register_classes(iface: &JsValue, state: &Object);
	#[wasm_bindgen(js_name = linkInterface)]
	fn link_interface(iface: &JsValue, provider: &Object, consumer: &Object) -> Object;
	#[wasm_bindgen(js_name = disposeOwned)]
	fn dispose_owned(state: &Object);
	#[wasm_bindgen(js_name = callGuarded, catch)]
	fn call_guarded(state: &Object, f: &Function, args: &Array) -> Result<JsValue, JsValue>;
	#[wasm_bindgen(js_name = classifyError)]
	fn classify_error(e: &JsValue) -> Object;
	#[wasm_bindgen(js_name = hostError)]
	fn host_error(message: &str) -> JsValue;
	#[wasm_bindgen(js_name = hostProto)]
	fn host_proto(drop: &JsValue) -> JsValue;
	#[wasm_bindgen(js_name = hostClass)]
	fn host_class(proto: &JsValue, key: u32, ctor: &JsValue) -> JsValue;
	#[wasm_bindgen(js_name = addMethod)]
	fn add_method(proto: &JsValue, name: &str, f: &JsValue);
	#[wasm_bindgen(js_name = hostInstance)]
	fn host_instance(proto: &JsValue, key: u32, rep: u32, owned: bool, drop: &JsValue) -> JsValue;
	#[wasm_bindgen(js_name = hostRep)]
	fn host_rep(o: &JsValue, key: u32, take: bool) -> JsValue;
	#[wasm_bindgen(js_name = heldResource)]
	fn held_resource(v: &JsValue, escape: bool) -> JsValue;
	#[wasm_bindgen(js_name = expressFor)]
	fn express_for(obj: &JsValue, state: &Object, owned: bool) -> JsValue;
	#[wasm_bindgen(js_name = disposeHeld)]
	fn dispose_held(obj: &JsValue);
	#[wasm_bindgen(js_name = cacheGet)]
	async fn cache_get(key: &str) -> JsValue;
	#[wasm_bindgen(js_name = cachePut)]
	async fn cache_put(key: &str, source: &str, imports: &Array, core: &Array);
	#[wasm_bindgen(js_name = hostJs)]
	fn host_js(f: &js_sys::Function, owned: &Array, escaping: &Array, state: &Object, caller: &JsValue, is_async: bool) -> JsValue;
	#[wasm_bindgen(js_name = raceDeadline)]
	fn race_deadline(state: &Object, p: &Promise) -> Promise;
	#[wasm_bindgen(js_name = hasJspi)]
	fn has_jspi() -> bool;
	fn unspread(f: &JsValue) -> JsValue;
	#[wasm_bindgen(js_name = expressArgs)]
	fn express_args(args: &Array, state: &Object) -> Array;
	#[wasm_bindgen(js_name = canonicalDeep)]
	fn canonical_deep(v: &JsValue) -> JsValue;
	#[wasm_bindgen(catch)]
	fn invoke(state: &Object, f: &JsValue, this: &JsValue, construct: bool, args: &Array) -> Result<JsValue, JsValue>;
}

/// Makes and reads the JavaScript handles of one host resource type (for the JS SDK).
pub struct JsHandles {
	key: u32,
	hosts: HostTypes,
}

impl JsHandles {
	/// A handle to the host's resource `rep`: owned (the drop callback runs when a component
	/// drops it) or borrowed.
	pub fn handle(&self, rep: u32, owned: bool) -> Result<JsValue, Error> {
		let hosts = self.hosts.borrow();
		let host = hosts.get(&self.key).ok_or_else(|| Error::Type(format!("unknown resource type {}", self.key)))?;
		Ok(host_instance(&host.proto, self.key, rep, owned, &host.drop))
	}

	/// The `rep` of `handle`, if it is a handle of this type.
	pub fn rep(&self, handle: &JsValue) -> Option<u32> {
		host_rep(handle, self.key, false).as_f64().map(|r| r as u32)
	}
}

/// A component-defined resource held by the host: the owner's JS object. Disposed in its
/// owner with the last clone of its `Resource`; `None` once given away.
pub struct Held(RefCell<Option<JsValue>>);

pub type HeldRef = Rc<Held>;

impl Drop for Held {
	fn drop(&mut self) {
		if let Some(obj) = self.0.get_mut().take() {
			dispose_held(&obj);
		}
	}
}

/// A host resource type's JS side: its shared prototype and its drop callback.
#[derive(Clone)]
struct HostType {
	proto: JsValue,
	drop: JsValue,
}

type HostTypes = Rc<RefCell<HashMap<u32, HostType>>>;

/// What value conversion needs: the component's WIT, and the host resource types.
struct Cx<'a> {
	types: &'a Types,
	hosts: &'a HashMap<u32, HostType>,
	/// The component's state: component-defined resources can then move between it and
	/// the host.
	component: Option<&'a Object>,
	/// Set when converting for a host function the component calls: the borrowed handles
	/// it is given, emptied when it returns.
	lent: Option<&'a RefCell<Vec<HeldRef>>>,
	/// Only checking JS values against their types (`call_js`): handles aren't taken.
	check_only: bool,
}

/// Pinned `@bytecodealliance/preview2-shim` browser entry point.
const DEFAULT_SHIM_URL: &str = "https://cdn.jsdelivr.net/npm/@bytecodealliance/preview2-shim@0.32.0/dist/browser/index.js";

thread_local! {
	/// Base URL of jco's component-model runtime, if generated code imports it.
	static JCO_RUNTIME_URL: RefCell<Option<String>> = const { RefCell::new(None) };
	/// Recently transpiled components, newest last (see `transpiled`).
	static TRANSPILED: RefCell<VecDeque<(String, Rc<Transpiled>)>> = const { RefCell::new(VecDeque::new()) };
	/// Whether transpiled components are also kept in IndexedDB.
	static PERSISTENT: Cell<bool> = const { Cell::new(true) };
	/// Loads served from memory, from IndexedDB, and by transpiling.
	static STATS: Cell<[u32; 3]> = const { Cell::new([0; 3]) };
	static SHIM_URL: RefCell<String> = RefCell::new(DEFAULT_SHIM_URL.to_string());
	static SHIMS: RefCell<HashMap<String, JsValue>> = RefCell::new(HashMap::new());
}

pub fn set_persistent_cache(enabled: bool) {
	PERSISTENT.with(|p| p.set(enabled));
}

pub fn transpile_stats() -> [u32; 3] {
	STATS.with(Cell::get)
}

pub fn clear_memory_cache() {
	TRANSPILED.with(|c| c.borrow_mut().clear());
}

fn count(which: usize) {
	STATS.with(|s| {
		let mut v = s.get();
		v[which] += 1;
		s.set(v);
	});
}


pub fn set_jco_runtime_url(url: Option<&str>) {
	JCO_RUNTIME_URL.with(|u| *u.borrow_mut() = url.map(str::to_string));
}

/// How many transpiled components to keep.
const TRANSPILED_CACHE: usize = 32;

/// A component transpiled and its JS imported: what every load of the same bytes shares.
/// The generated module keeps no state outside `instantiate`, so sharing it is safe.
struct Transpiled {
	module: JsValue,
	/// The import keys the generated code looks up.
	imports: Vec<String>,
	/// Core modules, before limits are applied (each load has its own `Config`).
	core: Vec<(String, Vec<u8>)>,
}

/// The transpiled component cached under `key`, if any.
fn cached(key: &str) -> Option<Rc<Transpiled>> {
	let t = TRANSPILED.with(|c| c.borrow().iter().find(|(k, _)| *k == key).map(|(_, t)| t.clone()))?;
	count(0);
	Some(t)
}

/// Caches `t` under `key`.
fn remember(key: String, t: &Rc<Transpiled>) {
	TRANSPILED.with(|c| {
		let mut c = c.borrow_mut();
		if c.len() == TRANSPILED_CACHE {
			c.pop_front();
		}
		c.push_back((key, t.clone()));
	});
}

/// Imports the JavaScript of a pre-transpiled component, or reuses it for the same bytes.
async fn from_pretranspiled(name: &str, bytes: &[u8], p: Pretranspiled) -> Result<Rc<Transpiled>, Error> {
	// Keyed by what was loaded, not by anything the (untrusted) bytes claim.
	let key = format!("pretranspiled:{}", crate::sha256_hex(bytes));
	if let Some(t) = cached(&key) {
		return Ok(t);
	}
	let module = import_source(&p.source).await.map_err(|e| Error::Invalid(format!("{name}: {}", describe(&e))))?;
	let t = Rc::new(Transpiled { module, imports: p.imports, core: p.core });
	remember(key, &t);
	Ok(t)
}

/// Without the transpiler, browsers only load pre-transpiled components.
#[cfg(not(feature = "transpiler"))]
async fn transpiled(name: &str, _: &[u8], _: &[String]) -> Result<Rc<Transpiled>, Error> {
	Err(Error::Unsupported(format!(
		"{name}: loading a component in a browser needs crosscomponent's `transpiler` feature; load one made with `crosscomponent_transpile::pretranspile` instead"
	)))
}

/// Transpiles `bytes` and imports the generated JS, or reuses an earlier result for the
/// same bytes and runtime URL: from memory, or from IndexedDB in an earlier page visit.
#[cfg(feature = "transpiler")]
async fn transpiled(name: &str, bytes: &[u8], async_imports: &[String]) -> Result<Rc<Transpiled>, Error> {
	let runtime = JCO_RUNTIME_URL.with(|u| u.borrow().clone());
	// The same component transpiles differently with different async imports.
	let asyncs = match async_imports {
		[] => String::new(),
		a => format!(":async:{}", crate::sha256_hex(a.join("\n").as_bytes())),
	};
	let key = format!(
		"{}:{}:{}:{}{asyncs}",
		crosscomponent_transpile::VERSION,
		env!("CARGO_PKG_VERSION"),
		crate::sha256_hex(bytes),
		runtime.as_deref().unwrap_or("")
	);
	if let Some(t) = cached(&key) {
		return Ok(t);
	}
	let persistent = PERSISTENT.with(Cell::get);
	let stored = if persistent { from_record(&cache_get(&key).await) } else { None };
	let (source, imports, core, from_disk) = match stored {
		Some((source, imports, core)) => (source, imports, core, true),
		None => {
			let (source, imports, core) = crosscomponent_transpile::transpile(bytes, runtime, async_imports)
				.map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
			(source, imports, core, false)
		}
	};
	let module = import_source(&source).await.map_err(|e| Error::Invalid(format!("{name}: {}", describe(&e))))?;
	if persistent && !from_disk {
		let core_js: Array = core.iter().map(|(n, b)| Array::of2(&n.into(), &Uint8Array::from(b.as_slice()))).collect();
		let imports_js: Array = imports.iter().map(|i| JsValue::from_str(i)).collect();
		cache_put(&key, &source, &imports_js, &core_js).await;
	}
	count(if from_disk { 1 } else { 2 });
	let t = Rc::new(Transpiled { module, imports, core });
	remember(key, &t);
	Ok(t)
}

#[cfg(feature = "transpiler")]
use crosscomponent_transpile::Parts;

/// A record from IndexedDB, or `None` if there is none or it doesn't have the right shape.
#[cfg(feature = "transpiler")]
fn from_record(record: &JsValue) -> Option<Parts> {
	if record.is_null() || record.is_undefined() {
		return None;
	}
	let source = get(record, "source").as_string()?;
	let imports = get(record, "imports").dyn_into::<Array>().ok()?.iter().map(|i| i.as_string()).collect::<Option<_>>()?;
	let core = get(record, "core")
		.dyn_into::<Array>()
		.ok()?
		.iter()
		.map(|pair| {
			let name = Reflect::get_u32(&pair, 0).ok()?.as_string()?;
			let bytes = Reflect::get_u32(&pair, 1).ok()?.dyn_into::<Uint8Array>().ok()?.to_vec();
			Some((name, bytes))
		})
		.collect::<Option<_>>()?;
	Some((source, imports, core))
}

pub fn set_wasi_shim_url(url: &str) {
	SHIM_URL.with(|u| *u.borrow_mut() = url.to_string());
}

async fn shim() -> Result<JsValue, Error> {
	let url = SHIM_URL.with(|u| u.borrow().clone());
	if let Some(s) = SHIMS.with(|s| s.borrow().get(&url).cloned()) {
		return Ok(s);
	}
	let module = import_url(&url)
		.await
		.map_err(|e| Error::Invalid(format!("loading the WASI shim from {url}: {}", describe(&e))))?;
	SHIMS.with(|s| s.borrow_mut().insert(url, module.clone()));
	Ok(module)
}

type JsClosure = Closure<dyn Fn(Array) -> Result<JsValue, JsValue>>;
type SinkClosure = Closure<dyn Fn(Uint8Array)>;

struct Types {
	resolve: Resolve,
	world: WorldId,
	/// The component's resource types that the host defines -> their keys.
	handles: HashMap<TypeId, u32>,
}

struct Loaded {
	name: String,
	/// Transpiled for JSPI: its exports return promises.
	is_async: bool,
	instance: JsValue,
	/// `{ busy, name }`, shared with the guards around this component's exports.
	state: Object,
	types: Rc<Types>,
	exports: Vec<InterfaceName>,
	deps: Vec<ComponentId>,
	stdout: Rc<RefCell<Vec<u8>>>,
	stderr: Rc<RefCell<Vec<u8>>>,
	_closures: Vec<JsClosure>,
	_sinks: Vec<SinkClosure>,
}

pub struct Runtime {
	config: Config,
	components: BTreeMap<ComponentId, Loaded>,
	next_id: u64,
	/// The error raised by a host function, kept here while a JS exception unwinds the guest.
	pending: Rc<RefCell<Option<Error>>>,
	hosts: HostTypes,
}

impl Runtime {
	pub fn new(config: Config) -> Result<Self, Error> {
		Ok(Self { config, components: BTreeMap::new(), next_id: 0, pending: Rc::default(), hosts: HostTypes::default() })
	}

	pub fn config(&self) -> &Config {
		&self.config
	}

	pub async fn load(
		&mut self,
		name: &str,
		bytes: &[u8],
		config: Config,
		host: &HostDefs,
		fixed_id: Option<ComponentId>,
	) -> Result<ComponentId, Error> {
		let pre = match pretranspiled::is(bytes) {
			true => Some(Pretranspiled::decode(bytes).map_err(|e| crate::prefix(name, e))?),
			false => None,
		};
		let (resolve, world) = match &pre {
			Some(p) => p.world(),
			None => pretranspiled::world_of(bytes),
		}
		.map_err(|e| crate::prefix(name, e))?;
		let handles = host_handles(&resolve, host);
		let types = Rc::new(Types { resolve, world, handles });
		// Known before instantiating, so host functions can tell who calls them.
		let id = fixed_id.unwrap_or(ComponentId(self.next_id));
		let async_imports = self.async_imports(&types, host, config.blocking_sleeps);
		if !async_imports.is_empty() {
			if pre.is_some() {
				return Err(Error::Unsupported(format!(
					"{name}: a pre-transpiled component can't import async functions or use blocking_sleeps ({})",
					async_imports[0]
				)));
			}
			if !has_jspi() {
				return Err(Error::Unsupported(format!(
					"{name}: importing async functions ({}) needs JSPI (WebAssembly.Suspending)",
					async_imports[0]
				)));
			}
		}
		let transpiled = match pre {
			Some(p) => from_pretranspiled(name, bytes, p).await?,
			None => transpiled(name, bytes, &async_imports).await?,
		};

		let fuel = config.fuel.map_or(JsValue::NULL, |f| BigInt::from(f.min(i64::MAX as u64)).into());
		let timeout = config.timeout.map_or(JsValue::NULL, |t| JsValue::from_f64(t.as_secs_f64() * 1000.0));
		let state = new_state(name, &fuel, &timeout);

		// Imports, keyed the way the generated code looks them up (unversioned names).
		let imports = Object::new();
		let mut closures = Vec::new();
		let mut sinks = Vec::new();
		let mut deps = Vec::new();
		let stdout = Rc::new(RefCell::new(Vec::new()));
		let stderr = Rc::new(RefCell::new(Vec::new()));
		let mut wasi: Option<Object> = None;
		for key in &transpiled.imports {
			let value: JsValue = if key.starts_with("wasi:") {
				if wasi.is_none() {
					let (out_mode, out_sink) = sink(config.stdout, &stdout, &mut sinks);
					let (err_mode, err_sink) = sink(config.stderr, &stderr, &mut sinks);
					let args = config.args.iter().map(|a| JsValue::from_str(a)).collect::<Array>();
					let env = config
						.env
						.iter()
						.map(|(k, v)| Array::of2(&k.into(), &v.into()))
						.collect::<Array>();
					wasi = Some(wasi_imports(
						&shim().await?,
						args,
						env,
						out_mode,
						&out_sink,
						err_mode,
						&err_sink,
						&state,
						config.blocking_sleeps,
					));
				}
				get(wasi.as_ref().unwrap(), key)
			} else {
				let unresolved = || Error::UnresolvedImport { component: name.to_string(), import: key.clone() };
				if let Some(func) = types.world_import_func(key) {
					// A function imported at the top level of the world: from the host's `""`
					// interface, as `{ default: f }` (jco's convention).
					let def = host.interface(&InterfaceName::parse("")?).ok_or_else(unresolved)?;
					let f = match def.js_func(key) {
						Some(js) => js_import(&js, &types, func, &state, id),
						None => {
							let f = def.func(key).ok_or_else(unresolved)?;
							let closure = host_closure(
								types.clone(),
								func.clone(),
								f,
								self.pending.clone(),
								self.hosts.clone(),
								state.clone(),
								id,
							);
							let js = variadic(closure.as_ref()).into();
							closures.push(closure);
							js
						}
					};
					let obj = Object::new();
					set(&obj, "default", &f);
					set(&imports, key, &obj);
					continue;
				}
				let base = InterfaceName::parse(key)?.base;
				let (wanted, iface) = types
					.import_interfaces()
					.find(|(n, _)| n.base == base)
					.ok_or_else(|| Error::Unsupported(format!("{name}: import {key} is not an interface")))?;
				if let Some(def) = host.interface(&wanted) {
					let ctx = HostCtx { types: &types, def: &def, wanted: &wanted, component: name, state: &state, id };
					ctx.object(iface, &self.hosts, &self.pending, &mut closures)?.into()
				} else {
					let (&pid, provider) = self.provider_for(&wanted, host).ok_or_else(unresolved)?;
					let export = provider.exports.iter().find(|e| wanted.accepts(e)).unwrap();
					let iface_obj = provider.export_object(export);
					if iface_obj.is_undefined() {
						return Err(unresolved());
					}
					if !deps.contains(&pid) {
						deps.push(pid);
					}
					link_interface(&iface_obj, &provider.state, &state).into()
				}
			};
			set(&imports, key, &value);
		}

		// Core modules, rewritten to enforce the fuel and memory limits (see limits.rs).
		let limits = Limits { fuel: config.fuel, max_memory: config.max_memory, timeout: config.timeout.is_some() };
		let files = Map::new();
		for (n, b) in &transpiled.core {
			let b = limits::apply(b, limits).map_err(|e| Error::Invalid(format!("{name}: {n}: {e}")))?;
			files.set(&JsValue::from_str(n), &Uint8Array::from(b.as_slice()));
		}
		self.pending.borrow_mut().take();
		let instance = instantiate(&transpiled.module, &files, &imports, &state).await.map_err(|e| self.error(name, &e))?;

		let exports: Vec<InterfaceName> = types.export_interfaces().map(|(n, _)| n).collect();
		for e in &exports {
			register_classes(&get(&instance, &e.to_string()), &state);
		}
		if fixed_id.is_none() {
			self.next_id += 1;
		}
		self.components.insert(
			id,
			Loaded {
				name: name.to_string(),
				is_async: !async_imports.is_empty(),
				instance,
				state,
				types,
				exports,
				deps,
				stdout,
				stderr,
				_closures: closures,
				_sinks: sinks,
			},
		);
		Ok(id)
	}

	/// The component that an import of `wanted` links to, when no host interface provides
	/// it: the one chosen with `set_provider`, or the most recently loaded.
	fn provider_for(&self, wanted: &InterfaceName, host: &HostDefs) -> Option<(&ComponentId, &Loaded)> {
		self.components
			.iter()
			.rev()
			.filter(|(_, c)| c.exports.iter().any(|e| wanted.accepts(e)))
			.find(|(_, c)| host.provider(wanted).is_none_or(|p| p == c.name))
	}

	/// The functions a component imports that return promises, named as jco takes them
	/// (`iface#func`, with and without the version; a bare name at the top level): async
	/// host functions, and everything imported from an async component.
	fn async_imports(&self, types: &Types, host: &HostDefs, blocking_sleeps: bool) -> Vec<String> {
		let resolve = &types.resolve;
		let mut out = Vec::new();
		// `blocking_sleeps`: WASI's waits suspend the guest.
		if blocking_sleeps {
			for (wanted, _) in types.import_interfaces().filter(|(n, _)| n.base == "wasi:io/poll") {
				for f in ["[method]pollable.block", "poll"] {
					out.push(format!("{wanted}#{f}"));
					out.push(format!("{}#{f}", wanted.base));
				}
			}
		}
		let host_async = |def: &HostInterface, f: &str| {
			def.js_func(f).map(|j| j.is_async).or_else(|| def.func(f).map(|h| h.is_async())).unwrap_or(false)
		};
		if let Some(def) = InterfaceName::parse("").ok().and_then(|n| host.interface(&n)) {
			for item in resolve.worlds[types.world].imports.values() {
				if let WorldItem::Function(f) = item
					&& host_async(&def, &f.name)
				{
					out.push(f.name.clone());
				}
			}
		}
		for (wanted, iface) in types.import_interfaces() {
			if wanted.base.starts_with("wasi:") {
				continue;
			}
			let funcs = resolve.interfaces[iface].functions.keys();
			let all = match host.interface(&wanted) {
				Some(def) => {
					let asyncs: Vec<&String> = funcs.filter(|f| host_async(&def, f)).collect();
					for f in asyncs {
						out.push(format!("{wanted}#{f}"));
						out.push(format!("{}#{f}", wanted.base));
					}
					continue;
				}
				None => self.provider_for(&wanted, host).is_some_and(|(_, p)| p.is_async),
			};
			if all {
				for f in funcs {
					out.push(format!("{wanted}#{f}"));
					out.push(format!("{}#{f}", wanted.base));
				}
			}
		}
		out.sort();
		out.dedup();
		out
	}

	/// The component, WIT function and JS object (instance or interface) for a call.
	fn callee(&self, id: ComponentId, interface: &str, func: &str) -> Result<(&Loaded, &WitFunc, JsValue), Error> {
		let c = self.components.get(&id).ok_or(Error::NoSuchComponent(id))?;
		let no_export = || Error::NoSuchExport(format!("{}: {interface}#{func}", c.name));
		if interface.is_empty() {
			let wit = c.types.world_export_func(func).ok_or_else(no_export)?;
			return Ok((c, wit, c.instance.clone()));
		}
		let wanted = InterfaceName::parse(interface)?;
		let (export, iface) = c
			.types
			.export_interfaces()
			.find(|(n, _)| wanted.accepts(n))
			.ok_or_else(|| Error::NoSuchExport(format!("{}: {interface}", c.name)))?;
		let wit = c.types.resolve.interfaces[iface].functions.get(func).ok_or_else(no_export)?;
		Ok((c, wit, c.export_object(&export)))
	}

	pub async fn call(rt: &RefCell<Self>, id: ComponentId, interface: &str, func: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
		let c = Callee::of(rt, id, interface, func)?;
		let (wit, target) = (&c.wit, &c.target);
		if wit.params.len() != args.len() {
			return Err(Error::Type(format!("{interface}#{func} takes {} arguments, got {}", wit.params.len(), args.len())));
		}
		let resolve = &c.types.resolve;
		let js_args = Array::new();
		{
			let hosts = c.hosts.borrow();
			let cx = &Cx { types: &c.types, hosts: &hosts, component: Some(&c.state), lent: None, check_only: false };
			for (p, v) in wit.params.iter().zip(args) {
				js_args.push(&to_js(cx, &p.ty, v)?);
			}
		}
		let (f, this, construct) = js_callee(resolve, wit, target, &js_args, &c.name)?;
		c.pending.borrow_mut().take();
		// Not borrowing `hosts` meanwhile: an async component may be waiting on the host.
		let settled = settle(invoke(&c.state, &f, &this, construct, &js_args)).await;
		let hosts = c.hosts.borrow();
		let cx = &Cx { types: &c.types, hosts: &hosts, component: Some(&c.state), lent: None, check_only: false };
		match settled {
			Ok(ret) => Ok(match &wit.result {
				None => vec![],
				Some(ty) => match result_types(resolve, ty) {
					Some((ok, _)) => vec![Val::Result(Ok(opt_from_js(cx, ok, &ret)?))],
					None => vec![from_js(cx, ty, &ret)?],
				},
			}),
			Err(e) => {
				let info = classify_error(&e);
				if get(&info, "kind").as_string().as_deref() == Some("component")
					&& let Some((_, err)) = wit.result.as_ref().and_then(|t| result_types(resolve, t))
				{
					return Ok(vec![Val::Result(Err(opt_from_js(cx, err, &get(&info, "payload"))?))]);
				}
				Err(error_from(&c.pending, &c.name, &e))
			}
		}
	}

	pub async fn call_js(rt: &RefCell<Self>, id: ComponentId, interface: &str, func: &str, args: &Array) -> Result<JsValue, Error> {
		let c = Callee::of(rt, id, interface, func)?;
		let (wit, target) = (&c.wit, &c.target);
		if wit.params.len() != args.length() as usize {
			return Err(Error::Type(format!("{interface}#{func} takes {} arguments, got {}", wit.params.len(), args.length())));
		}
		let resolve = &c.types.resolve;
		// jco would coerce mistyped arguments ("x" for a u32 becomes 0): check them first.
		{
			let hosts = c.hosts.borrow();
			let cx = &Cx { types: &c.types, hosts: &hosts, component: Some(&c.state), lent: None, check_only: true };
			for (p, a) in wit.params.iter().zip(args.iter()) {
				from_js(cx, &p.ty, &a).map_err(|e| match e {
					Error::Type(m) => Error::Type(format!("{interface}#{func}: argument {}: {m}", p.name)),
					e => e,
				})?;
			}
		}
		let returns_result = wit.result.as_ref().and_then(|t| result_types(resolve, t)).is_some();
		let js_args = express_args(args, &c.state);
		let (f, this, construct) = js_callee(resolve, wit, target, &js_args, &c.name)?;
		c.pending.borrow_mut().take();
		match settle(invoke(&c.state, &f, &this, construct, &js_args)).await {
			Ok(ret) => {
				let ret = canonical_deep(&ret);
				Ok(if returns_result { tagged("ok", Some(ret)) } else { ret })
			}
			Err(e) => {
				let info = classify_error(&e);
				if returns_result && get(&info, "kind").as_string().as_deref() == Some("component") {
					return Ok(tagged("err", Some(canonical_deep(&get(&info, "payload")))));
				}
				Err(error_from(&c.pending, &c.name, &e))
			}
		}
	}

	pub fn js_handles(&self, ty: ResourceType) -> JsHandles {
		JsHandles { key: ty.0, hosts: self.hosts.clone() }
	}

	/// Turns a thrown JS value into an `Error`, preferring a pending host-function error.
	fn error(&self, name: &str, e: &JsValue) -> Error {
		error_from(&self.pending, name, e)
	}
}

/// What a call needs of the runtime, copied out so the runtime isn't borrowed while the
/// guest runs: an async host function may call in again meanwhile (`Caller`).
struct Callee {
	name: String,
	types: Rc<Types>,
	state: Object,
	wit: WitFunc,
	target: JsValue,
	hosts: HostTypes,
	pending: Rc<RefCell<Option<Error>>>,
}

impl Callee {
	fn of(rt: &RefCell<Runtime>, id: ComponentId, interface: &str, func: &str) -> Result<Callee, Error> {
		let rt = rt
			.try_borrow()
			.map_err(|_| Error::Reentrant("the runtime is busy (loading or unloading)".into()))?;
		let (c, wit, target) = rt.callee(id, interface, func)?;
		Ok(Callee {
			name: c.name.clone(),
			types: c.types.clone(),
			state: c.state.clone(),
			wit: wit.clone(),
			target,
			hosts: rt.hosts.clone(),
			pending: rt.pending.clone(),
		})
	}
}

/// Turns a thrown JS value into an `Error`, preferring a pending host-function error.
fn error_from(pending: &RefCell<Option<Error>>, name: &str, e: &JsValue) -> Error {
	if let Some(err) = pending.borrow_mut().take() {
		return err;
	}
	let info = classify_error(e);
	let text = |k| get(&info, k).as_string().unwrap_or_default();
	match text("kind").as_str() {
		"fuel" => Error::OutOfFuel,
		"timeout" => Error::Timeout,
		"exit" => Error::Exit(get(&info, "code").as_f64().unwrap_or(1.0) as i32),
		"reentrant" => Error::Reentrant(text("message")),
		"host" => Error::Host(text("message")),
		"component" => Error::Trap(format!("{name}: unexpected error result {:?}", get(&info, "payload"))),
		_ => Error::Trap(format!("{name}: {}", text("message"))),
	}
}

impl Runtime {
	/// Unloads `id`, first dropping (in their owners) the resources it still holds.
	pub fn define_resource(&mut self, drop: DropFn) -> ResourceType {
		// Leaked to JS on purpose: finalizers may call it after the runtime is gone.
		self.define_resource_js(Closure::<dyn Fn(u32)>::new(move |rep| drop(rep)).into_js_value())
	}

	/// A host resource type whose drop callback is the JS function `drop(rep)`.
	pub fn define_resource_js(&mut self, drop: JsValue) -> ResourceType {
		let mut hosts = self.hosts.borrow_mut();
		let key = hosts.len() as u32;
		hosts.insert(key, HostType { proto: host_proto(&drop), drop });
		ResourceType(key)
	}

	pub fn unload(&mut self, id: ComponentId) -> Result<(), Error> {
		let c = self.components.remove(&id).ok_or(Error::NoSuchComponent(id))?;
		dispose_owned(&c.state);
		Ok(())
	}

	pub fn dependents(&self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		self.get(id)?;
		Ok(self.components.iter().filter(|(_, c)| c.deps.contains(&id)).map(|(&i, _)| i).collect())
	}

	pub fn dependencies(&self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		Ok(self.get(id)?.deps.clone())
	}

	pub fn components(&self) -> Vec<ComponentId> {
		self.components.keys().copied().collect()
	}

	pub fn exports(&self, id: ComponentId) -> Result<Vec<InterfaceName>, Error> {
		Ok(self.get(id)?.exports.clone())
	}

	pub fn output(&self, id: ComponentId, stderr: bool) -> Result<String, Error> {
		let c = self.get(id)?;
		let buf = if stderr { &c.stderr } else { &c.stdout };
		Ok(String::from_utf8_lossy(&buf.borrow()).into_owned())
	}

	fn get(&self, id: ComponentId) -> Result<&Loaded, Error> {
		self.components.get(&id).ok_or(Error::NoSuchComponent(id))
	}
}

impl Loaded {
	/// The JS object for an exported interface (jco keys it by full name).
	fn export_object(&self, export: &InterfaceName) -> JsValue {
		get(&self.instance, &export.to_string())
	}
}

impl Types {
	fn interfaces<'a>(
		&'a self,
		items: impl Iterator<Item = (&'a WorldKey, &'a WorldItem)> + 'a,
	) -> impl Iterator<Item = (InterfaceName, wit_parser::InterfaceId)> + 'a {
		items.filter_map(|(key, item)| match (key, item) {
			(WorldKey::Interface(_), WorldItem::Interface { id, .. }) => {
				let name = self.resolve.id_of(*id)?;
				Some((InterfaceName::parse(&name).ok()?, *id))
			}
			_ => None,
		})
	}

	fn import_interfaces(&self) -> impl Iterator<Item = (InterfaceName, wit_parser::InterfaceId)> + '_ {
		self.interfaces(self.resolve.worlds[self.world].imports.iter())
	}

	fn export_interfaces(&self) -> impl Iterator<Item = (InterfaceName, wit_parser::InterfaceId)> + '_ {
		self.interfaces(self.resolve.worlds[self.world].exports.iter())
	}

	fn world_import_func(&self, name: &str) -> Option<&WitFunc> {
		self.resolve.worlds[self.world].imports.iter().find_map(|(key, item)| match (key, item) {
			(WorldKey::Name(n), WorldItem::Function(f)) if n == name => Some(f),
			_ => None,
		})
	}

	fn world_export_func(&self, name: &str) -> Option<&WitFunc> {
		self.resolve.worlds[self.world].exports.iter().find_map(|(key, item)| match (key, item) {
			(WorldKey::Name(n), WorldItem::Function(f)) if n == name => Some(f),
			_ => None,
		})
	}
}

fn sink(out: Output, buf: &Rc<RefCell<Vec<u8>>>, sinks: &mut Vec<SinkClosure>) -> (&'static str, JsValue) {
	match out {
		Output::Discard => ("discard", JsValue::UNDEFINED),
		Output::Inherit => ("inherit", JsValue::UNDEFINED),
		Output::Capture => {
			let buf = buf.clone();
			let closure: SinkClosure = Closure::new(move |bytes: Uint8Array| {
				let mut b = buf.borrow_mut();
				if b.len() < 1 << 20 {
					b.extend(bytes.to_vec());
				}
			});
			let f = closure.as_ref().clone();
			sinks.push(closure);
			("capture", f)
		}
	}
}

/// Host function `f` as an import of the component whose state is `state`.
fn host_closure(
	types: Rc<Types>,
	func: WitFunc,
	f: HostFunc,
	pending: Rc<RefCell<Option<Error>>>,
	hosts: HostTypes,
	state: Object,
	id: ComponentId,
) -> JsClosure {
	Closure::new(move |args: Array| -> Result<JsValue, JsValue> {
		// Borrowed handles only last for the call (for an async function, until it settles).
		let lent: Rc<RefCell<Vec<HeldRef>>> = Rc::new(RefCell::new(Vec::new()));
		let finish = {
			let pending = pending.clone();
			let lent = lent.clone();
			move |r: Result<JsValue, Error>| {
				for held in lent.take() {
					held.0.borrow_mut().take();
				}
				r.map_err(|e| {
					let err = host_error(&e.to_string());
					*pending.borrow_mut() = Some(e);
					err
				})
			}
		};
		let vals = {
			let hosts = hosts.borrow();
			let cx = &Cx { types: &types, hosts: &hosts, component: Some(&state), lent: Some(&lent), check_only: false };
			func.params.iter().enumerate().map(|(i, p)| from_js(cx, &p.ty, &args.get(i as u32))).collect::<Result<Vec<_>, _>>()
		};
		let vals = match vals {
			Ok(v) => v,
			Err(e) => return finish(Err(e)),
		};
		let results = |out: Result<Vec<Val>, String>, hosts: &HostTypes, lent: &RefCell<Vec<HeldRef>>| {
			let out = out.map_err(Error::Host)?;
			let hosts = hosts.borrow();
			let cx = &Cx { types: &types, hosts: &hosts, component: Some(&state), lent: Some(lent), check_only: false };
			match (&func.result, out.as_slice()) {
				(None, []) => Ok(JsValue::UNDEFINED),
				// For a `result` this is `{tag, val}`, which jco's import glue accepts.
				(Some(ty), [v]) => to_js(cx, ty, v),
				_ => Err(Error::Type(format!("host function {} returned {} values", func.name, out.len()))),
			}
		};
		match &f {
			HostFunc::Sync(f) => {
				let r = results(f(id, &vals), &hosts, &lent);
				finish(r)
			}
			HostFunc::Async(f) => {
				// The guest is suspended (JSPI) until the promise settles, or its deadline passes.
				let fut = f(id, vals);
				let (types, func, hosts, st, lent) = (types.clone(), func.clone(), hosts.clone(), state.clone(), lent.clone());
				let promise = wasm_bindgen_futures::future_to_promise(async move {
					let out = fut.await;
					let results = |out: Result<Vec<Val>, String>| -> Result<JsValue, Error> {
						let out = out.map_err(Error::Host)?;
						let hosts = hosts.borrow();
						let cx = &Cx { types: &types, hosts: &hosts, component: Some(&st), lent: Some(&lent), check_only: false };
						match (&func.result, out.as_slice()) {
							(None, []) => Ok(JsValue::UNDEFINED),
							(Some(ty), [v]) => to_js(cx, ty, v),
							_ => Err(Error::Type(format!("host function {} returned {} values", func.name, out.len()))),
						}
					};
					finish(results(out))
				});
				Ok(race_deadline(&state, &promise).into())
			}
		}
	})
}

/// The result of a call into a component, waiting for it if the component is async (JSPI).
async fn settle(r: Result<JsValue, JsValue>) -> Result<JsValue, JsValue> {
	match r {
		Ok(v) if v.is_instance_of::<Promise>() => wasm_bindgen_futures::JsFuture::from(v.unchecked_into::<Promise>()).await,
		other => other,
	}
}

/// JavaScript host function `js` as an import of component `id` (whose state is `state`).
fn js_import(js: &JsHostFn, types: &Types, func: &WitFunc, state: &Object, id: ComponentId) -> JsValue {
	let caller = if js.with_caller { JsValue::from_f64(id.index() as f64) } else { JsValue::UNDEFINED };
	host_js(&js.f, &owned_handles(types, func), &escaping_params(types, func), state, &caller, js.is_async)
}

fn get(obj: &JsValue, key: &str) -> JsValue {
	Reflect::get(obj, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

fn set(obj: &JsValue, key: &str, value: &JsValue) {
	let _ = Reflect::set(obj, &JsValue::from_str(key), value);
}

fn describe(e: &JsValue) -> String {
	if let Some(err) = e.dyn_ref::<js_sys::Error>() {
		return format!("{}: {}", err.name(), err.message());
	}
	e.as_string().unwrap_or_else(|| format!("{e:?}"))
}

/// The JS function to call for `wit`, its `this`, and whether to construct. Resource
/// functions live on the class jco exports: `new C(..)`, `self.method(..)` (the handle is
/// taken off the front of `args`), `C.function(..)`.
fn js_callee(
	resolve: &Resolve,
	wit: &WitFunc,
	target: &JsValue,
	args: &Array,
	component: &str,
) -> Result<(JsValue, JsValue, bool), Error> {
	let class = |t: &TypeId| get(target, &resolve.types[*t].name.as_deref().unwrap_or("").to_upper_camel_case());
	let (f, this, construct) = match &wit.kind {
		FunctionKind::Freestanding => (get(target, &wit.name.to_lower_camel_case()), JsValue::UNDEFINED, false),
		FunctionKind::Constructor(t) => (class(t), JsValue::UNDEFINED, true),
		FunctionKind::Static(t) => (get(&class(t), &wit.item_name().to_lower_camel_case()), class(t), false),
		FunctionKind::Method(t) => {
			let this = args.shift();
			(get(&get(&class(t), "prototype"), &wit.item_name().to_lower_camel_case()), this, false)
		}
		_ => return Err(Error::Unsupported(format!("async function {}", wit.name))),
	};
	if !f.is_function() {
		return Err(Error::NoSuchExport(format!("{component}: {}", wit.name)));
	}
	Ok((f, this, construct))
}

/// Maps the component's resource types that the host defines to their keys.
fn host_handles(resolve: &Resolve, host: &HostDefs) -> HashMap<TypeId, u32> {
	let mut out = HashMap::new();
	for (tid, def) in resolve.types.iter() {
		if !matches!(def.kind, TypeDefKind::Resource) {
			continue;
		}
		let (TypeOwner::Interface(iid), Some(rname)) = (def.owner, &def.name) else { continue };
		let Some(iface) = resolve.id_of(iid).and_then(|n| InterfaceName::parse(&n).ok()) else { continue };
		if let Some(ty) = host.interface(&iface).and_then(|i| i.resource(rname)) {
			out.insert(tid, ty.0);
		}
	}
	out
}

/// Builds the import object of a host interface for one component.
struct HostCtx<'a> {
	types: &'a Rc<Types>,
	def: &'a HostInterface<'a>,
	wanted: &'a InterfaceName,
	component: &'a str,
	/// The importing component's state.
	state: &'a Object,
	/// The importing component's id.
	id: ComponentId,
}

impl HostCtx<'_> {
	fn missing(&self, item: &str) -> Error {
		Error::UnresolvedImport { component: self.component.to_string(), import: format!("{}#{item}", self.wanted) }
	}

	/// The import for host function `func`, as a JS function taking its arguments spread:
	/// the host's JavaScript function (JS SDK), or a Rust closure converting to `Val`s.
	fn closure(
		&self,
		func: &WitFunc,
		pending: &Rc<RefCell<Option<Error>>>,
		hosts: &HostTypes,
		closures: &mut Vec<JsClosure>,
	) -> Result<JsValue, Error> {
		if let Some(js) = self.def.js_func(&func.name) {
			return Ok(js_import(&js, self.types, func, self.state, self.id));
		}
		let f = self.def.func(&func.name).ok_or_else(|| self.missing(&func.name))?;
		let closure = host_closure(self.types.clone(), func.clone(), f, pending.clone(), hosts.clone(), self.state.clone(), self.id);
		let js = variadic(closure.as_ref()).into();
		closures.push(closure);
		Ok(js)
	}

	/// Freestanding functions become functions; each resource becomes a class, with its
	/// methods on the type's shared prototype and its statics on the class.
	fn object(
		&self,
		iface: InterfaceId,
		hosts: &HostTypes,
		pending: &Rc<RefCell<Option<Error>>>,
		closures: &mut Vec<JsClosure>,
	) -> Result<Object, Error> {
		let resolve = &self.types.resolve;
		let i = &resolve.interfaces[iface];
		let obj = Object::new();
		let mut classes: HashMap<TypeId, (JsValue, JsValue)> = HashMap::new();
		for (rname, &tid) in &i.types {
			if !matches!(resolve.types[tid].kind, TypeDefKind::Resource) {
				continue;
			}
			let key = self.def.resource(rname).ok_or_else(|| self.missing(rname))?.0;
			let proto = hosts.borrow().get(&key).map(|h| h.proto.clone()).ok_or_else(|| self.missing(rname))?;
			let ctor = match i.functions.values().find(|f| f.kind == FunctionKind::Constructor(tid)) {
				Some(f) => self.closure(f, pending, hosts, closures)?,
				None => JsValue::UNDEFINED,
			};
			let class = host_class(&proto, key, &ctor);
			set(&obj, &rname.to_upper_camel_case(), &class);
			classes.insert(tid, (proto, class));
		}
		for (fname, f) in &i.functions {
			let class = |t: &TypeId| classes.get(t).ok_or_else(|| self.missing(fname));
			match &f.kind {
				FunctionKind::Constructor(_) => {}
				FunctionKind::Freestanding => {
					set(&obj, &fname.to_lower_camel_case(), &self.closure(f, pending, hosts, closures)?);
				}
				FunctionKind::Method(t) => {
					let (proto, _) = class(t)?;
					let method = unspread(&self.closure(f, pending, hosts, closures)?);
					add_method(proto, &f.item_name().to_lower_camel_case(), &method);
				}
				FunctionKind::Static(t) => {
					let (_, class) = class(t)?;
					set(class, &f.item_name().to_lower_camel_case(), &self.closure(f, pending, hosts, closures)?);
				}
				_ => return Err(Error::Unsupported(format!("{}: async host function {fname}", self.component))),
			}
		}
		Ok(obj)
	}
}

/// `[index, key]` for each parameter of `func` that is an owned handle to a host resource:
/// a JS host function taking one owns it from then on (no drop callback for it).
fn owned_handles(types: &Types, func: &WitFunc) -> Array {
	let resolve = &types.resolve;
	func.params
		.iter()
		.enumerate()
		.filter_map(|(i, p)| match kind(resolve, &p.ty) {
			Some(TypeDefKind::Handle(h @ Handle::Own(_))) => {
				let key = types.handles.get(&resource_root(resolve, h))?;
				Some(Array::of2(&JsValue::from(i as u32), &JsValue::from(*key)))
			}
			_ => None,
		})
		.collect()
}

/// The indices of the parameters of `func` that can hold owned handles to component-defined
/// resources: a JS host function taking one owns the resource from then on.
fn escaping_params(types: &Types, func: &WitFunc) -> Array {
	fn owns(types: &Types, ty: &Type, depth: u32) -> bool {
		let resolve = &types.resolve;
		let any = |ts: Vec<&Type>| ts.into_iter().any(|t| owns(types, t, depth + 1));
		let Some(k) = kind(resolve, ty) else { return false };
		depth < 64
			&& match k {
				TypeDefKind::Handle(h @ Handle::Own(_)) => !types.handles.contains_key(&resource_root(resolve, h)),
				TypeDefKind::Record(r) => any(r.fields.iter().map(|f| &f.ty).collect()),
				TypeDefKind::Tuple(t) => any(t.types.iter().collect()),
				TypeDefKind::Variant(v) => any(v.cases.iter().filter_map(|c| c.ty.as_ref()).collect()),
				TypeDefKind::Option(t) | TypeDefKind::List(t) | TypeDefKind::FixedLengthList(t, _) => owns(types, t, depth + 1),
				TypeDefKind::Result(r) => any(r.ok.iter().chain(r.err.iter()).collect()),
				_ => false,
			}
	}
	func.params
		.iter()
		.enumerate()
		.filter(|(_, p)| owns(types, &p.ty, 0))
		.map(|(i, _)| JsValue::from(i as u32))
		.collect()
}

/// The resource type a handle refers to, following `use` aliases.
fn resource_root(resolve: &Resolve, h: &Handle) -> TypeId {
	let (Handle::Own(mut id) | Handle::Borrow(mut id)) = *h;
	while let TypeDefKind::Type(Type::Id(next)) = resolve.types[id].kind {
		id = next;
	}
	id
}

fn host_type<'a>(cx: &'a Cx<'_>, h: &Handle) -> Option<(u32, &'a HostType)> {
	let key = *cx.types.handles.get(&resource_root(&cx.types.resolve, h))?;
	Some((key, cx.hosts.get(&key)?))
}

fn handle_to_js(cx: &Cx, h: &Handle, r: &Resource) -> Result<JsValue, Error> {
	let owned = matches!(h, Handle::Own(_));
	let Some((key, host)) = host_type(cx, h) else {
		// A component-defined resource the host holds.
		let state = cx.component.ok_or_else(|| Error::Unsupported("component-defined resources here".into()))?;
		let held = r.held.as_ref().ok_or_else(|| Error::Type(format!("expected a component's resource, got {r:?}")))?;
		let obj = if owned { held.0.borrow_mut().take() } else { held.0.borrow().clone() };
		let obj = obj.ok_or_else(|| Error::Type(format!("{r:?} was given away, or was a borrow that ended")))?;
		return Ok(express_for(&obj, state, owned));
	};
	if r.ty.0 != key {
		return Err(Error::Type(format!("expected a handle of resource type {key}, got {r:?}")));
	}
	Ok(host_instance(&host.proto, key, r.rep, owned, &host.drop))
}

fn handle_from_js(cx: &Cx, h: &Handle, js: &JsValue) -> Result<Val, Error> {
	if cx.check_only {
		// Any object: jco checks the handle's class itself.
		return if js.is_object() { Ok(Val::Bool(true)) } else { Err(Error::Type(format!("expected a resource handle, got {js:?}"))) };
	}
	let owned = matches!(h, Handle::Own(_));
	let Some((key, _)) = host_type(cx, h) else {
		if cx.component.is_none() {
			return Err(Error::Unsupported("component-defined resources here".into()));
		}
		if !owned && cx.lent.is_none() {
			return Err(Error::Type("a component returned a borrowed handle".into()));
		}
		// An owned handle leaves the component (so unloading it won't drop the resource).
		let found = held_resource(js, owned);
		let key = get(&found, "key").as_f64().ok_or_else(|| Error::Type(format!("not a component's resource: {js:?}")))?;
		let held = Rc::new(Held(RefCell::new(Some(get(&found, "obj")))));
		let r = Resource::held(ResourceType(key as u32), held.clone());
		let Some(lent) = cx.lent.filter(|_| !owned) else { return Ok(Val::Resource(r)) };
		// Lent to a host function for the duration of the call (see `host_closure`).
		lent.borrow_mut().push(held);
		return Ok(Val::Resource(r.borrow()));
	};
	let rep = host_rep(js, key, owned).as_f64().ok_or_else(|| Error::Type(format!("not a handle of resource type {key}")))?;
	Ok(Val::Resource(Resource::host(ResourceType(key), rep as u32, owned)))
}

// ---- Values: crosscomponent::Val <-> jco's JavaScript representation ----

/// Follows type aliases.
fn kind<'a>(resolve: &'a Resolve, ty: &Type) -> Option<&'a TypeDefKind> {
	let mut ty = *ty;
	loop {
		match ty {
			Type::Id(id) => match &resolve.types[id].kind {
				TypeDefKind::Type(t) => ty = *t,
				k => return Some(k),
			},
			_ => return None,
		}
	}
}

fn result_types<'a>(resolve: &'a Resolve, ty: &Type) -> Option<(Option<&'a Type>, Option<&'a Type>)> {
	match kind(resolve, ty) {
		Some(TypeDefKind::Result(r)) => Some((r.ok.as_ref(), r.err.as_ref())),
		_ => None,
	}
}

fn is_option(resolve: &Resolve, ty: &Type) -> bool {
	matches!(kind(resolve, ty), Some(TypeDefKind::Option(_)))
}

fn mismatch(ty: &Type, v: impl std::fmt::Debug) -> Error {
	Error::Type(format!("expected {ty:?}, got {v:?}"))
}

fn tagged(tag: &str, val: Option<JsValue>) -> JsValue {
	let obj = Object::new();
	set(&obj, "tag", &JsValue::from_str(tag));
	if let Some(v) = val {
		set(&obj, "val", &v);
	}
	obj.into()
}

fn opt_to_js(cx: &Cx, ty: Option<&Type>, v: &Option<Box<Val>>) -> Result<Option<JsValue>, Error> {
	match (ty, v) {
		(Some(t), Some(v)) => Ok(Some(to_js(cx, t, v)?)),
		(None, None) => Ok(None),
		_ => Err(Error::Type(format!("payload {v:?} doesn't match {ty:?}"))),
	}
}

fn to_js(cx: &Cx, ty: &Type, v: &Val) -> Result<JsValue, Error> {
	let resolve = &cx.types.resolve;
	let num = |x: f64| Ok(JsValue::from_f64(x));
	match (ty, v) {
		(Type::Bool, Val::Bool(b)) => Ok(JsValue::from_bool(*b)),
		(Type::U8, Val::U8(x)) => num(*x as f64),
		(Type::S8, Val::S8(x)) => num(*x as f64),
		(Type::U16, Val::U16(x)) => num(*x as f64),
		(Type::S16, Val::S16(x)) => num(*x as f64),
		(Type::U32, Val::U32(x)) => num(*x as f64),
		(Type::S32, Val::S32(x)) => num(*x as f64),
		(Type::F32, Val::F32(x)) => num(*x as f64),
		(Type::F64, Val::F64(x)) => num(*x),
		(Type::U64, Val::U64(x)) => Ok(BigInt::from(*x).into()),
		(Type::S64, Val::S64(x)) => Ok(BigInt::from(*x).into()),
		(Type::Char, Val::Char(c)) => Ok(JsValue::from_str(&c.to_string())),
		(Type::String, Val::String(s)) => Ok(JsValue::from_str(s)),
		(Type::Id(_), _) => {
			let k = kind(resolve, ty).ok_or_else(|| mismatch(ty, v))?;
			match (k, v) {
				(TypeDefKind::Record(r), Val::Record(fields)) => {
					let obj = Object::new();
					for f in &r.fields {
						let fv = fields
							.iter()
							.find(|(n, _)| *n == f.name)
							.map(|(_, v)| v)
							.ok_or_else(|| Error::Type(format!("record is missing field {}", f.name)))?;
						set(&obj, &f.name.to_lower_camel_case(), &to_js(cx, &f.ty, fv)?);
					}
					Ok(obj.into())
				}
				(TypeDefKind::Tuple(t), Val::Tuple(xs)) if t.types.len() == xs.len() => {
					t.types.iter().zip(xs).map(|(t, x)| to_js(cx, t, x)).collect::<Result<Array, _>>().map(Into::into)
				}
				(TypeDefKind::Flags(fl), Val::Flags(set_flags)) => {
					let obj = Object::new();
					for f in &fl.flags {
						set(&obj, &f.name.to_lower_camel_case(), &JsValue::from_bool(set_flags.contains(&f.name)));
					}
					Ok(obj.into())
				}
				(TypeDefKind::Variant(var), Val::Variant(case, payload)) => {
					let c = var.cases.iter().find(|c| c.name == *case).ok_or_else(|| mismatch(ty, v))?;
					Ok(tagged(case, opt_to_js(cx, c.ty.as_ref(), payload)?))
				}
				(TypeDefKind::Enum(e), Val::Enum(case)) if e.cases.iter().any(|c| c.name == *case) => {
					Ok(JsValue::from_str(case))
				}
				(TypeDefKind::Option(t), Val::Option(o)) => {
					let nested = is_option(resolve, t);
					match (o, nested) {
						(None, false) => Ok(JsValue::UNDEFINED),
						(None, true) => Ok(tagged("none", None)),
						(Some(x), false) => to_js(cx, t, x),
						(Some(x), true) => Ok(tagged("some", Some(to_js(cx, t, x)?))),
					}
				}
				(TypeDefKind::Result(r), Val::Result(res)) => match res {
					Ok(p) => Ok(tagged("ok", opt_to_js(cx, r.ok.as_ref(), p)?)),
					Err(p) => Ok(tagged("err", opt_to_js(cx, r.err.as_ref(), p)?)),
				},
				(TypeDefKind::List(Type::U8), Val::Bytes(b)) => Ok(Uint8Array::from(b.as_slice()).into()),
				(TypeDefKind::List(t), Val::List(xs)) => list_to_js(cx, t, xs),
				(TypeDefKind::Handle(h), Val::Resource(r)) => handle_to_js(cx, h, r),
				(TypeDefKind::Resource | TypeDefKind::Handle(_) | TypeDefKind::Future(_) | TypeDefKind::Stream(_), _) => {
					Err(Error::Unsupported("resources, futures and streams as values".into()))
				}
				_ => Err(mismatch(ty, v)),
			}
		}
		_ => Err(mismatch(ty, v)),
	}
}

/// Lists of numbers become typed arrays, as in jco.
fn list_to_js(cx: &Cx, t: &Type, xs: &[Val]) -> Result<JsValue, Error> {
	macro_rules! typed {
		($variant:ident, $rust:ty, $js:ty) => {{
			let v = xs
				.iter()
				.map(|x| match x {
					Val::$variant(n) => Ok(*n),
					other => Err(mismatch(t, other)),
				})
				.collect::<Result<Vec<$rust>, _>>()?;
			Ok(<$js>::from(v.as_slice()).into())
		}};
	}
	match t {
		Type::U8 => typed!(U8, u8, Uint8Array),
		Type::S8 => typed!(S8, i8, js_sys::Int8Array),
		Type::U16 => typed!(U16, u16, js_sys::Uint16Array),
		Type::S16 => typed!(S16, i16, js_sys::Int16Array),
		Type::U32 => typed!(U32, u32, js_sys::Uint32Array),
		Type::S32 => typed!(S32, i32, js_sys::Int32Array),
		Type::U64 => typed!(U64, u64, js_sys::BigUint64Array),
		Type::S64 => typed!(S64, i64, js_sys::BigInt64Array),
		Type::F32 => typed!(F32, f32, js_sys::Float32Array),
		Type::F64 => typed!(F64, f64, js_sys::Float64Array),
		_ => xs.iter().map(|x| to_js(cx, t, x)).collect::<Result<Array, _>>().map(Into::into),
	}
}

fn opt_from_js(cx: &Cx, ty: Option<&Type>, js: &JsValue) -> Result<Option<Box<Val>>, Error> {
	match ty {
		Some(t) => Ok(Some(Box::new(from_js(cx, t, js)?))),
		None => Ok(None),
	}
}

fn from_js(cx: &Cx, ty: &Type, js: &JsValue) -> Result<Val, Error> {
	let resolve = &cx.types.resolve;
	fn int<T: TryFrom<i64>>(ty: &Type, js: &JsValue) -> Result<T, Error> {
		let f = js.as_f64().ok_or_else(|| mismatch(ty, js))?;
		if f.fract() != 0.0 {
			return Err(mismatch(ty, js));
		}
		T::try_from(f as i64).map_err(|_| mismatch(ty, js))
	}
	Ok(match ty {
		Type::Bool => Val::Bool(js.as_bool().ok_or_else(|| mismatch(ty, js))?),
		Type::U8 => Val::U8(int(ty, js)?),
		Type::S8 => Val::S8(int(ty, js)?),
		Type::U16 => Val::U16(int(ty, js)?),
		Type::S16 => Val::S16(int(ty, js)?),
		Type::U32 => Val::U32(int(ty, js)?),
		Type::S32 => Val::S32(int(ty, js)?),
		Type::U64 => Val::U64(match js.as_f64() {
			Some(_) => int(ty, js)?,
			None => u64::try_from(js.clone()).map_err(|_| mismatch(ty, js))?,
		}),
		Type::S64 => Val::S64(match js.as_f64() {
			Some(_) => int(ty, js)?,
			None => i64::try_from(js.clone()).map_err(|_| mismatch(ty, js))?,
		}),
		Type::F32 => Val::F32(js.as_f64().ok_or_else(|| mismatch(ty, js))? as f32),
		Type::F64 => Val::F64(js.as_f64().ok_or_else(|| mismatch(ty, js))?),
		Type::Char => {
			let s = js.as_string().ok_or_else(|| mismatch(ty, js))?;
			let mut chars = s.chars();
			match (chars.next(), chars.next()) {
				(Some(c), None) => Val::Char(c),
				_ => return Err(mismatch(ty, js)),
			}
		}
		Type::String => Val::String(js.as_string().ok_or_else(|| mismatch(ty, js))?),
		Type::ErrorContext => return Err(Error::Unsupported("error-context values".into())),
		Type::Id(_) => {
			let k = kind(resolve, ty).ok_or_else(|| mismatch(ty, js))?;
			let tag = || get(js, "tag").as_string().ok_or_else(|| mismatch(ty, js));
			match k {
				TypeDefKind::Record(r) => Val::Record(
					r.fields
						.iter()
						.map(|f| Ok((f.name.clone(), from_js(cx, &f.ty, &get(js, &f.name.to_lower_camel_case()))?)))
						.collect::<Result<_, Error>>()?,
				),
				TypeDefKind::Tuple(t) => Val::Tuple(
					t.types
						.iter()
						.enumerate()
						.map(|(i, t)| from_js(cx, t, &Reflect::get_u32(js, i as u32).unwrap_or_default()))
						.collect::<Result<_, _>>()?,
				),
				TypeDefKind::Flags(fl) => Val::Flags(
					fl.flags
						.iter()
						.filter(|f| get(js, &f.name.to_lower_camel_case()).is_truthy())
						.map(|f| f.name.clone())
						.collect(),
				),
				TypeDefKind::Variant(var) => {
					let tag = tag()?;
					let c = var.cases.iter().find(|c| c.name == tag).ok_or_else(|| mismatch(ty, js))?;
					Val::Variant(tag, opt_from_js(cx, c.ty.as_ref(), &get(js, "val"))?)
				}
				TypeDefKind::Enum(e) => {
					let s = js.as_string().filter(|s| e.cases.iter().any(|c| c.name == *s));
					Val::Enum(s.ok_or_else(|| mismatch(ty, js))?)
				}
				TypeDefKind::Option(t) => {
					if is_option(resolve, t) {
						match tag()?.as_str() {
							"none" => Val::Option(None),
							_ => Val::Option(Some(Box::new(from_js(cx, t, &get(js, "val"))?))),
						}
					} else if js.is_undefined() || js.is_null() {
						Val::Option(None)
					} else {
						Val::Option(Some(Box::new(from_js(cx, t, js)?)))
					}
				}
				TypeDefKind::Result(r) => match tag()?.as_str() {
					"ok" => Val::Result(Ok(opt_from_js(cx, r.ok.as_ref(), &get(js, "val"))?)),
					"err" => Val::Result(Err(opt_from_js(cx, r.err.as_ref(), &get(js, "val"))?)),
					_ => return Err(mismatch(ty, js)),
				},
				// `list<u8>`: one copy out of a typed array (what jco gives), into `Val::Bytes`.
				TypeDefKind::List(Type::U8) => match js.dyn_ref::<Uint8Array>() {
					Some(_) if cx.check_only => Val::Bytes(Vec::new()),
					Some(a) => Val::Bytes(a.to_vec()),
					None => {
						let len = get(js, "length").as_f64().ok_or_else(|| mismatch(ty, js))? as u32;
						Val::Bytes(
							(0..len)
								.map(|i| int::<u8>(&Type::U8, &Reflect::get_u32(js, i).unwrap_or_default()))
								.collect::<Result<_, _>>()?,
						)
					}
				},
				TypeDefKind::List(t) => {
					let len = get(js, "length").as_f64().ok_or_else(|| mismatch(ty, js))? as u32;
					Val::List(
						(0..len)
							.map(|i| from_js(cx, t, &Reflect::get_u32(js, i).unwrap_or_default()))
							.collect::<Result<_, _>>()?,
					)
				}
				TypeDefKind::Handle(h) => handle_from_js(cx, h, js)?,
				TypeDefKind::Resource | TypeDefKind::Future(_) | TypeDefKind::Stream(_) => {
					return Err(Error::Unsupported("futures and streams as values".into()));
				}
				_ => return Err(Error::Unsupported(format!("values of type {k:?}"))),
			}
		}
	})
}
