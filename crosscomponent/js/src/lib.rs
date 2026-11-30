//! wasm-bindgen exports for the JavaScript SDK. `index.js` wraps them in the public API
//! (`Runtime.create`, ...); see README.md.

use async_lock::Mutex;
use crosscomponent::{Caller, ComponentId, Config, Error, JsHandles, Output, ResourceType, Runtime};
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use std::{cell::Cell, rc::Rc, time::Duration};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

/// A runtime, shared by the promises of its operations, which run one at a time, except
/// for calls made while a call is suspended in an async host function.
#[wasm_bindgen(js_name = RawRuntime)]
pub struct RawRuntime {
	inner: Rc<Mutex<Runtime>>,
	/// Calls in while a call holding `inner` is suspended.
	caller: Caller,
	/// How many calls hold `inner` (0 or 1).
	calling: Rc<Cell<u32>>,
}

/// Counts a call in `RawRuntime::calling` while it lives.
struct Calling(Rc<Cell<u32>>);

impl Calling {
	fn new(c: &Rc<Cell<u32>>) -> Self {
		c.set(c.get() + 1);
		Calling(c.clone())
	}
}

impl Drop for Calling {
	fn drop(&mut self) {
		self.0.set(self.0.get() - 1);
	}
}

#[wasm_bindgen(js_class = RawRuntime)]
impl RawRuntime {
	#[wasm_bindgen(constructor)]
	pub fn new(config: JsValue) -> Result<RawRuntime, JsValue> {
		let rt = Runtime::new(to_config(&config)?).map_err(to_js)?;
		let caller = rt.caller();
		Ok(RawRuntime { inner: Rc::new(Mutex::new(rt)), caller, calling: Rc::default() })
	}

	#[wasm_bindgen(js_name = hostFunc)]
	pub fn host_func(&self, interface: &str, name: &str, f: Function, with_caller: bool, is_async: bool) -> Result<(), JsValue> {
		self.now()?.host_func_js_opts(interface, name, f, with_caller, is_async).map_err(to_js)?;
		Ok(())
	}

	#[wasm_bindgen(js_name = hostResource)]
	pub fn host_resource(&self, interface: &str, name: &str, drop: Function) -> Result<RawResourceType, JsValue> {
		let mut rt = self.now()?;
		let ty = rt.host_resource_js(interface, name, drop).map_err(to_js)?;
		Ok(RawResourceType { handles: rt.js_handles(ty), _ty: ty })
	}

	pub fn load(&self, name: String, bytes: Uint8Array, config: JsValue) -> Promise {
		let inner = self.inner.clone();
		let bytes = bytes.to_vec();
		future_to_promise(async move {
			let mut rt = inner.lock().await;
			let config = if config.is_undefined() || config.is_null() {
				None
			} else {
				Some(to_config(&config)?)
			};
			let id = match config {
				Some(c) => rt.load_with(&name, &bytes, c).await,
				None => rt.load(&name, &bytes).await,
			};
			Ok(id_js(id.map_err(to_js)?))
		})
	}

	/// `items`: `[{ name, bytes, config? }]`.
	#[wasm_bindgen(js_name = loadAll)]
	pub fn load_all(&self, items: Array) -> Promise {
		let inner = self.inner.clone();
		future_to_promise(async move {
			let mut rt = inner.lock().await;
			let mut owned = Vec::new();
			for item in items.iter() {
				let name = get(&item, "name").as_string().ok_or_else(|| type_error("loadAll: an item has no name"))?;
				let bytes = get(&item, "bytes").dyn_into::<Uint8Array>().map_err(|_| type_error("loadAll: bytes must be a Uint8Array"))?;
				let config = get(&item, "config");
				let config = if config.is_undefined() { Config::default() } else { to_config(&config)? };
				owned.push((name, bytes.to_vec(), config));
			}
			let refs: Vec<_> = owned.iter().map(|(n, b, c)| (n.as_str(), b.as_slice(), c.clone())).collect();
			let ids = rt.load_all_with(&refs).await.map_err(to_js)?;
			Ok(ids.into_iter().map(id_js).collect::<Array>().into())
		})
	}

	pub fn call(&self, id: f64, interface: String, func: String, args: Array) -> Promise {
		let (inner, caller, calling) = (self.inner.clone(), self.caller, self.calling.clone());
		future_to_promise(async move {
			// JS only runs during a call if that call is suspended (in an async host function):
			// this call goes in at once, as the guest is waiting, rather than wait for the lock.
			if calling.get() > 0 && inner.try_lock().is_none() {
				return caller.call_js(to_id(id), &interface, &func, &args).await.map_err(to_js);
			}
			let mut rt = inner.lock().await;
			let _calling = Calling::new(&calling);
			rt.call_js(to_id(id), &interface, &func, &args).await.map_err(to_js)
		})
	}

	pub fn run(&self, id: f64) -> Promise {
		let inner = self.inner.clone();
		future_to_promise(async move {
			let mut rt = inner.lock().await;
			rt.run(to_id(id)).await.map_err(to_js)?;
			Ok(JsValue::UNDEFINED)
		})
	}

	pub fn reload(&self, id: f64, bytes: Uint8Array) -> Promise {
		let inner = self.inner.clone();
		let bytes = bytes.to_vec();
		future_to_promise(async move {
			let mut rt = inner.lock().await;
			rt.reload(to_id(id), &bytes).await.map_err(to_js)?;
			Ok(JsValue::UNDEFINED)
		})
	}

	pub fn unload(&self, id: f64) -> Result<(), JsValue> {
		self.now()?.unload(to_id(id)).map_err(to_js)
	}

	#[wasm_bindgen(js_name = unloadWithDependents)]
	pub fn unload_with_dependents(&self, id: f64) -> Result<Array, JsValue> {
		let ids = self.now()?.unload_with_dependents(to_id(id)).map_err(to_js)?;
		Ok(ids.into_iter().map(id_js).collect())
	}

	#[wasm_bindgen(js_name = setProvider)]
	pub fn set_provider(&self, interface: &str, provider: Option<String>) -> Result<(), JsValue> {
		self.now()?.set_provider(interface, provider.as_deref()).map_err(to_js)
	}

	pub fn components(&self) -> Result<Array, JsValue> {
		Ok(self.now()?.components().into_iter().map(id_js).collect())
	}

	pub fn exports(&self, id: f64) -> Result<Array, JsValue> {
		let names = self.now()?.exports(to_id(id)).map_err(to_js)?;
		Ok(names.iter().map(|n| JsValue::from_str(&n.to_string())).collect())
	}

	pub fn dependencies(&self, id: f64) -> Result<Array, JsValue> {
		Ok(self.now()?.dependencies(to_id(id)).map_err(to_js)?.into_iter().map(id_js).collect())
	}

	pub fn stdout(&self, id: f64) -> Result<String, JsValue> {
		self.now()?.stdout(to_id(id)).map_err(to_js)
	}

	pub fn stderr(&self, id: f64) -> Result<String, JsValue> {
		self.now()?.stderr(to_id(id)).map_err(to_js)
	}

	/// The runtime, if no operation is running (synchronous methods can't wait).
	fn now(&self) -> Result<async_lock::MutexGuard<'_, Runtime>, JsValue> {
		self.inner.try_lock().ok_or_else(|| {
			let e = js_sys::Error::new("the runtime is busy: await the running operation first");
			let _ = Reflect::set(&e, &"kind".into(), &"Busy".into());
			e.into()
		})
	}
}

/// A host resource type: makes and reads its handles.
#[wasm_bindgen(js_name = RawResourceType)]
pub struct RawResourceType {
	handles: JsHandles,
	_ty: ResourceType,
}

#[wasm_bindgen(js_class = RawResourceType)]
impl RawResourceType {
	pub fn own(&self, rep: u32) -> Result<JsValue, JsValue> {
		self.handles.handle(rep, true).map_err(to_js)
	}

	pub fn borrow(&self, rep: u32) -> Result<JsValue, JsValue> {
		self.handles.handle(rep, false).map_err(to_js)
	}

	#[wasm_bindgen(js_name = repOf)]
	pub fn rep_of(&self, handle: JsValue) -> Option<u32> {
		self.handles.rep(&handle)
	}
}

#[wasm_bindgen]
pub fn inspect(bytes: Uint8Array) -> Result<JsValue, JsValue> {
	let info = crosscomponent::inspect(&bytes.to_vec()).map_err(to_js)?;
	let names = |v: &[crosscomponent::InterfaceName]| v.iter().map(|n| JsValue::from_str(&n.to_string())).collect::<Array>();
	let strings = |v: &[String]| v.iter().map(|s| JsValue::from_str(s)).collect::<Array>();
	let out = Object::new();
	set(&out, "imports", &names(&info.imports));
	set(&out, "exports", &names(&info.exports));
	set(&out, "importFuncs", &strings(&info.import_funcs));
	set(&out, "exportFuncs", &strings(&info.export_funcs));
	let requires: Vec<_> = info.requires().cloned().collect();
	set(&out, "requires", &names(&requires));
	let functions = Object::new();
	for (iface, funcs) in &info.functions {
		set(&functions, iface, &strings(funcs));
	}
	set(&out, "functions", &functions);
	Ok(out.into())
}

#[wasm_bindgen(js_name = setWasiShimUrl)]
pub fn set_wasi_shim_url(url: &str) {
	crosscomponent::set_wasi_shim_url(url);
}

#[wasm_bindgen(js_name = setJcoRuntimeUrl)]
pub fn set_jco_runtime_url(url: Option<String>) {
	crosscomponent::set_jco_runtime_url(url.as_deref());
}

#[wasm_bindgen(js_name = setPersistentCache)]
pub fn set_persistent_cache(enabled: bool) {
	crosscomponent::set_persistent_cache(enabled);
}

fn get(obj: &JsValue, key: &str) -> JsValue {
	Reflect::get(obj, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

fn set(obj: &JsValue, key: &str, value: &JsValue) {
	let _ = Reflect::set(obj, &JsValue::from_str(key), value);
}

fn id_js(id: ComponentId) -> JsValue {
	JsValue::from_f64(id.index() as f64)
}

fn to_id(id: f64) -> ComponentId {
	ComponentId::from_index(id as u64)
}

fn type_error(message: &str) -> JsValue {
	js_sys::TypeError::new(message).into()
}

/// A JS `Error` for `e`, with `kind` (the variant's name) and its fields.
fn to_js(e: Error) -> JsValue {
	let err = js_sys::Error::new(&e.to_string());
	let kind = match &e {
		Error::Invalid(_) => "Invalid",
		Error::UnresolvedImport { component, import } | Error::Denied { component, import } => {
			set(&err, "component", &component.into());
			set(&err, "import", &import.into());
			if matches!(e, Error::Denied { .. }) { "Denied" } else { "UnresolvedImport" }
		}
		Error::Ambiguous { interface, providers } => {
			set(&err, "interface", &interface.into());
			set(&err, "providers", &providers.iter().map(JsValue::from).collect::<Array>());
			"Ambiguous"
		}
		Error::Cycle(names) => {
			set(&err, "components", &names.iter().map(JsValue::from).collect::<Array>());
			"Cycle"
		}
		Error::Unsupported(_) => "Unsupported",
		Error::NoSuchComponent(_) => "NoSuchComponent",
		Error::NoSuchExport(_) => "NoSuchExport",
		Error::InUse { dependents, .. } => {
			set(&err, "dependents", &dependents.iter().map(|d| id_js(*d)).collect::<Array>());
			"InUse"
		}
		Error::Type(_) => "Type",
		Error::Trap(_) => "Trap",
		Error::OutOfFuel => "OutOfFuel",
		Error::Timeout => "Timeout",
		Error::Reentrant(_) => "Reentrant",
		Error::Exit(code) => {
			set(&err, "code", &JsValue::from(*code));
			"Exit"
		}
		Error::Host(_) => "Host",
	};
	set(&err, "kind", &kind.into());
	err.into()
}

/// A `Config` from `{ args, env, stdout, stderr, fuel, maxMemory, timeout, allowImports, blockingSleeps }`
/// (all optional; `timeout` in milliseconds).
fn to_config(v: &JsValue) -> Result<Config, JsValue> {
	let mut c = Config::default();
	if v.is_undefined() || v.is_null() {
		return Ok(c);
	}
	let strings = |v: JsValue, what: &str| -> Result<Vec<String>, JsValue> {
		let a = v.dyn_into::<Array>().map_err(|_| type_error(&format!("{what} must be an array of strings")))?;
		a.iter().map(|s| s.as_string().ok_or_else(|| type_error(&format!("{what} must be an array of strings")))).collect()
	};
	let field = |k: &str| {
		let x = get(v, k);
		(!x.is_undefined()).then_some(x)
	};
	if let Some(a) = field("args") {
		c.args = strings(a, "args")?;
	}
	if let Some(env) = field("env") {
		let entries = Object::entries(env.dyn_ref::<Object>().ok_or_else(|| type_error("env must be an object"))?);
		c.env = entries
			.iter()
			.map(|e| {
				let e = Array::from(&e);
				Ok((e.get(0).as_string().unwrap_or_default(), e.get(1).as_string().ok_or_else(|| type_error("env values must be strings"))?))
			})
			.collect::<Result<_, JsValue>>()?;
	}
	let output = |x: JsValue, what: &str| match x.as_string().as_deref() {
		Some("discard") => Ok(Output::Discard),
		Some("inherit") => Ok(Output::Inherit),
		Some("capture") => Ok(Output::Capture),
		_ => Err(type_error(&format!("{what} must be 'discard', 'inherit' or 'capture'"))),
	};
	if let Some(x) = field("stdout") {
		c.stdout = output(x, "stdout")?;
	}
	if let Some(x) = field("stderr") {
		c.stderr = output(x, "stderr")?;
	}
	let number = |x: JsValue, what: &str| -> Result<Option<f64>, JsValue> {
		if x.is_null() {
			return Ok(None);
		}
		if x.is_bigint() {
			let n = u64::try_from(x).map_err(|_| type_error(&format!("{what} must be a non-negative number or null")))?;
			return Ok(Some(n as f64));
		}
		x.as_f64().filter(|n| *n >= 0.0).map(Some).ok_or_else(|| type_error(&format!("{what} must be a non-negative number or null")))
	};
	if let Some(x) = field("fuel") {
		c.fuel = number(x, "fuel")?.map(|n| n as u64);
	}
	if let Some(x) = field("maxMemory") {
		c.max_memory = number(x, "maxMemory")?.map(|n| n as usize);
	}
	if let Some(x) = field("timeout") {
		c.timeout = number(x, "timeout")?.map(|ms| Duration::from_secs_f64(ms / 1000.0));
	}
	if let Some(x) = field("allowImports") {
		c.allow_imports = if x.is_null() { None } else { Some(strings(x, "allowImports")?) };
	}
	if let Some(x) = field("blockingSleeps") {
		c.blocking_sleeps = x.as_bool().ok_or_else(|| type_error("blockingSleeps must be a boolean"))?;
	}
	Ok(c)
}
