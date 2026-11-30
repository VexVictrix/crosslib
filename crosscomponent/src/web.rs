//! Browser backend: components are transpiled to JavaScript + core modules in-process with
//! js-component-bindgen (the Rust core of jco), then instantiated by the browser. Values are
//! converted between `Val` and jco's JavaScript conventions using the component's WIT,
//! decoded with wit-parser. See DESIGN.md.

use crate::{
	ComponentId, Config, Error, HostFn, InterfaceName, Output, Val,
	limits::{self, Limits},
};
use heck::ToLowerCamelCase;
use js_component_bindgen::{InstantiationMode, TranspileOpts, transpile};
use js_sys::{Array, BigInt, Function, Map, Object, Reflect, Uint8Array};
use std::{
	cell::RefCell,
	collections::{BTreeMap, HashMap},
	rc::Rc,
};
use wasm_bindgen::{JsCast, prelude::*};
use wit_parser::{
	Function as WitFunc, Resolve, Type, TypeDefKind, WorldId, WorldItem, WorldKey,
	decoding::{DecodedWasm, decode},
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
	) -> Object;
	fn variadic(f: &JsValue) -> Function;
	#[wasm_bindgen(js_name = newState)]
	fn new_state(name: &str, fuel: &JsValue) -> Object;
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
}

/// Pinned `@bytecodealliance/preview2-shim` browser entry point.
const DEFAULT_SHIM_URL: &str = "https://cdn.jsdelivr.net/npm/@bytecodealliance/preview2-shim@0.32.0/dist/browser/index.js";

thread_local! {
	static SHIM_URL: RefCell<String> = RefCell::new(DEFAULT_SHIM_URL.to_string());
	static SHIMS: RefCell<HashMap<String, JsValue>> = RefCell::new(HashMap::new());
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
}

struct Loaded {
	name: String,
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
}

impl Runtime {
	pub fn new(config: Config) -> Result<Self, Error> {
		Ok(Self { config, components: BTreeMap::new(), next_id: 0, pending: Rc::default() })
	}

	pub fn config(&self) -> &Config {
		&self.config
	}

	pub async fn load(
		&mut self,
		name: &str,
		bytes: &[u8],
		config: Config,
		host: &BTreeMap<InterfaceName, BTreeMap<String, HostFn>>,
	) -> Result<ComponentId, Error> {
		let types = match decode(bytes).map_err(|e| Error::Invalid(format!("{name}: {e:#}")))? {
			DecodedWasm::Component(resolve, world) => Rc::new(Types { resolve, world }),
			DecodedWasm::WitPackage(..) => return Err(Error::Invalid(format!("{name}: a WIT package, not a component"))),
		};
		let opts = TranspileOpts {
			name: "guest".into(),
			instantiation_mode: Some(InstantiationMode::Async),
			no_typescript: true,
			nodejs_compat_disabled: true,
			base64_cutoff: 0,
			..Default::default()
		};
		let out = transpile(bytes, opts).map_err(|e| Error::Invalid(format!("{name}: {e:#}")))?;

		let fuel = config.fuel.map_or(JsValue::NULL, |f| BigInt::from(f.min(i64::MAX as u64)).into());
		let state = new_state(name, &fuel);

		// Imports, keyed the way the generated code looks them up (unversioned names).
		let imports = Object::new();
		let mut closures = Vec::new();
		let mut sinks = Vec::new();
		let mut deps = Vec::new();
		let stdout = Rc::new(RefCell::new(Vec::new()));
		let stderr = Rc::new(RefCell::new(Vec::new()));
		let mut wasi: Option<Object> = None;
		for key in &out.imports {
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
					wasi = Some(wasi_imports(&shim().await?, args, env, out_mode, &out_sink, err_mode, &err_sink));
				}
				get(wasi.as_ref().unwrap(), key)
			} else {
				let unresolved = || Error::UnresolvedImport { component: name.to_string(), import: key.clone() };
				let base = InterfaceName::parse(key)?.base;
				let (wanted, iface) = types
					.import_interfaces()
					.find(|(n, _)| n.base == base)
					.ok_or_else(|| Error::Unsupported(format!("{name}: import {key} is not an interface")))?;
				if let Some((_, funcs)) = host.iter().find(|(n, _)| wanted.accepts(n)) {
					let iface_types = &types.resolve.interfaces[iface].types;
					if iface_types.values().any(|t| matches!(types.resolve.types[*t].kind, TypeDefKind::Resource)) {
						return Err(Error::Unsupported(format!("{name}: import {wanted} (resources from the host)")));
					}
					let obj = Object::new();
					for (fname, func) in &types.resolve.interfaces[iface].functions {
						let f = funcs.get(fname).cloned().ok_or_else(|| Error::UnresolvedImport {
							component: name.to_string(),
							import: format!("{wanted}#{fname}"),
						})?;
						let closure = host_closure(types.clone(), func.clone(), f, self.pending.clone());
						set(&obj, &fname.to_lower_camel_case(), &variadic(closure.as_ref()));
						closures.push(closure);
					}
					obj.into()
				} else {
					let (&pid, provider) = self
						.components
						.iter()
						.rev()
						.find(|(_, c)| c.exports.iter().any(|e| wanted.accepts(e)))
						.ok_or_else(unresolved)?;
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

		let js = out
			.files
			.iter()
			.find(|(n, _)| n.ends_with(".js"))
			.ok_or_else(|| Error::Invalid(format!("{name}: transpiling produced no JavaScript")))?;
		let source = crate::jsfix::fix_loop_closures(&String::from_utf8_lossy(&js.1));
		let module = import_source(&source).await.map_err(|e| Error::Invalid(format!("{name}: {}", describe(&e))))?;
		// Core modules, rewritten to enforce the fuel and memory limits (see limits.rs).
		let limits = Limits { fuel: config.fuel, max_memory: config.max_memory };
		let files = Map::new();
		for (n, b) in out.files.iter().filter(|(n, _)| n.ends_with(".wasm")) {
			let b = limits::apply(b, limits).map_err(|e| Error::Invalid(format!("{name}: {n}: {e}")))?;
			files.set(&JsValue::from_str(n), &Uint8Array::from(b.as_slice()));
		}
		self.pending.borrow_mut().take();
		let instance = instantiate(&module, &files, &imports, &state).await.map_err(|e| self.error(name, &e))?;

		let exports: Vec<InterfaceName> = types.export_interfaces().map(|(n, _)| n).collect();
		for e in &exports {
			register_classes(&get(&instance, &e.to_string()), &state);
		}
		let id = ComponentId(self.next_id);
		self.next_id += 1;
		self.components.insert(
			id,
			Loaded {
				name: name.to_string(),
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

	pub async fn call(&mut self, id: ComponentId, interface: &str, func: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
		let c = self.components.get(&id).ok_or(Error::NoSuchComponent(id))?;
		let no_export = || Error::NoSuchExport(format!("{}: {interface}#{func}", c.name));
		let (wit, f) = if interface.is_empty() {
			let wit = c.types.world_export_func(func).ok_or_else(no_export)?;
			(wit, get(&c.instance, &func.to_lower_camel_case()))
		} else {
			let wanted = InterfaceName::parse(interface)?;
			let (export, iface) = c
				.types
				.export_interfaces()
				.find(|(n, _)| wanted.accepts(n))
				.ok_or_else(|| Error::NoSuchExport(format!("{}: {interface}", c.name)))?;
			let wit = c.types.resolve.interfaces[iface].functions.get(func).ok_or_else(no_export)?;
			(wit, get(&c.export_object(&export), &func.to_lower_camel_case()))
		};
		let f: Function = f.dyn_into().map_err(|_| no_export())?;
		if wit.params.len() != args.len() {
			return Err(Error::Type(format!("{interface}#{func} takes {} arguments, got {}", wit.params.len(), args.len())));
		}
		let resolve = &c.types.resolve;
		let js_args = Array::new();
		for (p, v) in wit.params.iter().zip(args) {
			js_args.push(&to_js(resolve, &p.ty, v)?);
		}
		self.pending.borrow_mut().take();
		match call_guarded(&c.state, &f, &js_args) {
			Ok(ret) => Ok(match &wit.result {
				None => vec![],
				Some(ty) => match result_types(resolve, ty) {
					Some((ok, _)) => vec![Val::Result(Ok(opt_from_js(resolve, ok, &ret)?))],
					None => vec![from_js(resolve, ty, &ret)?],
				},
			}),
			Err(e) => {
				let info = classify_error(&e);
				if get(&info, "kind").as_string().as_deref() == Some("component")
					&& let Some((_, err)) = wit.result.as_ref().and_then(|t| result_types(resolve, t))
				{
					return Ok(vec![Val::Result(Err(opt_from_js(resolve, err, &get(&info, "payload"))?))]);
				}
				Err(self.error(&c.name, &e))
			}
		}
	}

	/// Turns a thrown JS value into an `Error`, preferring a pending host-function error.
	fn error(&self, name: &str, e: &JsValue) -> Error {
		if let Some(err) = self.pending.borrow_mut().take() {
			return err;
		}
		let info = classify_error(e);
		let text = |k| get(&info, k).as_string().unwrap_or_default();
		match text("kind").as_str() {
			"fuel" => Error::OutOfFuel,
			"exit" => Error::Exit(get(&info, "code").as_f64().unwrap_or(1.0) as i32),
			"reentrant" => Error::Reentrant(text("message")),
			"host" => Error::Host(describe(e)),
			"component" => Error::Trap(format!("{name}: unexpected error result {:?}", get(&info, "payload"))),
			_ => Error::Trap(format!("{name}: {}", text("message"))),
		}
	}

	/// Unloads `id`, first dropping (in their owners) the resources it still holds.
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

fn host_closure(types: Rc<Types>, func: WitFunc, f: HostFn, pending: Rc<RefCell<Option<Error>>>) -> JsClosure {
	Closure::new(move |args: Array| -> Result<JsValue, JsValue> {
		let resolve = &types.resolve;
		let run = || -> Result<JsValue, Error> {
			let vals = func
				.params
				.iter()
				.enumerate()
				.map(|(i, p)| from_js(resolve, &p.ty, &args.get(i as u32)))
				.collect::<Result<Vec<_>, _>>()?;
			let out = f(&vals).map_err(Error::Host)?;
			match (&func.result, out.as_slice()) {
				(None, []) => Ok(JsValue::UNDEFINED),
				// For a `result` this is `{tag, val}`, which jco's import glue accepts.
				(Some(ty), [v]) => to_js(resolve, ty, v),
				_ => Err(Error::Type(format!("host function {} returned {} values", func.name, out.len()))),
			}
		};
		run().map_err(|e| {
			let err = host_error(&e.to_string());
			*pending.borrow_mut() = Some(e);
			err
		})
	})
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

fn opt_to_js(resolve: &Resolve, ty: Option<&Type>, v: &Option<Box<Val>>) -> Result<Option<JsValue>, Error> {
	match (ty, v) {
		(Some(t), Some(v)) => Ok(Some(to_js(resolve, t, v)?)),
		(None, None) => Ok(None),
		_ => Err(Error::Type(format!("payload {v:?} doesn't match {ty:?}"))),
	}
}

fn to_js(resolve: &Resolve, ty: &Type, v: &Val) -> Result<JsValue, Error> {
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
						set(&obj, &f.name.to_lower_camel_case(), &to_js(resolve, &f.ty, fv)?);
					}
					Ok(obj.into())
				}
				(TypeDefKind::Tuple(t), Val::Tuple(xs)) if t.types.len() == xs.len() => {
					t.types.iter().zip(xs).map(|(t, x)| to_js(resolve, t, x)).collect::<Result<Array, _>>().map(Into::into)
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
					Ok(tagged(case, opt_to_js(resolve, c.ty.as_ref(), payload)?))
				}
				(TypeDefKind::Enum(e), Val::Enum(case)) if e.cases.iter().any(|c| c.name == *case) => {
					Ok(JsValue::from_str(case))
				}
				(TypeDefKind::Option(t), Val::Option(o)) => {
					let nested = is_option(resolve, t);
					match (o, nested) {
						(None, false) => Ok(JsValue::UNDEFINED),
						(None, true) => Ok(tagged("none", None)),
						(Some(x), false) => to_js(resolve, t, x),
						(Some(x), true) => Ok(tagged("some", Some(to_js(resolve, t, x)?))),
					}
				}
				(TypeDefKind::Result(r), Val::Result(res)) => match res {
					Ok(p) => Ok(tagged("ok", opt_to_js(resolve, r.ok.as_ref(), p)?)),
					Err(p) => Ok(tagged("err", opt_to_js(resolve, r.err.as_ref(), p)?)),
				},
				(TypeDefKind::List(t), Val::List(xs)) => list_to_js(resolve, t, xs),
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
fn list_to_js(resolve: &Resolve, t: &Type, xs: &[Val]) -> Result<JsValue, Error> {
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
		_ => xs.iter().map(|x| to_js(resolve, t, x)).collect::<Result<Array, _>>().map(Into::into),
	}
}

fn opt_from_js(resolve: &Resolve, ty: Option<&Type>, js: &JsValue) -> Result<Option<Box<Val>>, Error> {
	match ty {
		Some(t) => Ok(Some(Box::new(from_js(resolve, t, js)?))),
		None => Ok(None),
	}
}

fn from_js(resolve: &Resolve, ty: &Type, js: &JsValue) -> Result<Val, Error> {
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
						.map(|f| Ok((f.name.clone(), from_js(resolve, &f.ty, &get(js, &f.name.to_lower_camel_case()))?)))
						.collect::<Result<_, Error>>()?,
				),
				TypeDefKind::Tuple(t) => Val::Tuple(
					t.types
						.iter()
						.enumerate()
						.map(|(i, t)| from_js(resolve, t, &Reflect::get_u32(js, i as u32).unwrap_or_default()))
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
					Val::Variant(tag, opt_from_js(resolve, c.ty.as_ref(), &get(js, "val"))?)
				}
				TypeDefKind::Enum(e) => {
					let s = js.as_string().filter(|s| e.cases.iter().any(|c| c.name == *s));
					Val::Enum(s.ok_or_else(|| mismatch(ty, js))?)
				}
				TypeDefKind::Option(t) => {
					if is_option(resolve, t) {
						match tag()?.as_str() {
							"none" => Val::Option(None),
							_ => Val::Option(Some(Box::new(from_js(resolve, t, &get(js, "val"))?))),
						}
					} else if js.is_undefined() || js.is_null() {
						Val::Option(None)
					} else {
						Val::Option(Some(Box::new(from_js(resolve, t, js)?)))
					}
				}
				TypeDefKind::Result(r) => match tag()?.as_str() {
					"ok" => Val::Result(Ok(opt_from_js(resolve, r.ok.as_ref(), &get(js, "val"))?)),
					"err" => Val::Result(Err(opt_from_js(resolve, r.err.as_ref(), &get(js, "val"))?)),
					_ => return Err(mismatch(ty, js)),
				},
				TypeDefKind::List(t) => {
					let len = get(js, "length").as_f64().ok_or_else(|| mismatch(ty, js))? as u32;
					Val::List(
						(0..len)
							.map(|i| from_js(resolve, t, &Reflect::get_u32(js, i).unwrap_or_default()))
							.collect::<Result<_, _>>()?,
					)
				}
				TypeDefKind::Resource | TypeDefKind::Handle(_) | TypeDefKind::Future(_) | TypeDefKind::Stream(_) => {
					return Err(Error::Unsupported("resources, futures and streams as values".into()));
				}
				_ => return Err(Error::Unsupported(format!("values of type {k:?}"))),
			}
		}
	})
}
