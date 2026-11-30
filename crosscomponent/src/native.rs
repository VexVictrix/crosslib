//! Native backend: wasmtime, one `Store` per component so components can be unloaded one
//! at a time. Calls between components go through host functions that forward the values
//! from one store to the other.

use crate::{ComponentId, Config, Error, HostFn, InterfaceName, Output, Val};
use std::{
	collections::BTreeMap,
	sync::{Arc, Mutex, TryLockError},
};
use wasmtime::{
	Engine, Store, StoreLimits, StoreLimitsBuilder, Trap,
	component::{Component, Func, Instance, Linker, Val as WVal, types::ComponentItem},
};
use wasmtime_wasi::{I32Exit, ResourceTable, WasiCtx, WasiCtxView, WasiView, p2::pipe::MemoryOutputPipe};

/// Captured output is capped at this many bytes per stream.
const CAPTURE_LIMIT: usize = 1 << 20;

struct Host {
	wasi: WasiCtx,
	table: ResourceTable,
	limits: StoreLimits,
}

impl WasiView for Host {
	fn ctx(&mut self) -> WasiCtxView<'_> {
		WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
	}
}

/// A component's store and instance. Locked for the duration of each call into it, which
/// is also how reentrant calls are detected.
struct Slot {
	name: String,
	store: Store<Host>,
	instance: Instance,
	fuel: Option<u64>,
}

impl Slot {
	/// Refuels the store before a call from outside.
	fn enter(&mut self) -> Result<(), Error> {
		self.store.set_fuel(self.fuel.unwrap_or(u64::MAX)).map_err(|e| Error::Invalid(e.to_string()))
	}

	fn call(&mut self, func: Func, args: &[WVal], results: &mut [WVal]) -> Result<(), Error> {
		self.enter()?;
		func.call(&mut self.store, args, results).map_err(|e| guest_error(&self.name, e))
	}
}

type SharedSlot = Arc<Mutex<Slot>>;

fn lock<'a>(slot: &'a SharedSlot, name: &str) -> Result<std::sync::MutexGuard<'a, Slot>, Error> {
	match slot.try_lock() {
		Ok(guard) => Ok(guard),
		Err(TryLockError::WouldBlock) => Err(Error::Reentrant(name.to_string())),
		// A host function panicked while the slot was locked; the store is still usable.
		Err(TryLockError::Poisoned(p)) => Ok(p.into_inner()),
	}
}

struct Loaded {
	name: String,
	slot: SharedSlot,
	exports: Vec<InterfaceName>,
	deps: Vec<ComponentId>,
	stdout: Option<MemoryOutputPipe>,
	stderr: Option<MemoryOutputPipe>,
}

pub struct Runtime {
	engine: Engine,
	config: Config,
	components: BTreeMap<ComponentId, Loaded>,
	next_id: u64,
}

impl Runtime {
	pub fn new(config: Config) -> Result<Self, Error> {
		let mut c = wasmtime::Config::new();
		c.consume_fuel(true);
		let engine = Engine::new(&c).map_err(|e| Error::Invalid(e.to_string()))?;
		Ok(Self { engine, config, components: BTreeMap::new(), next_id: 0 })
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
		let component = Component::new(&self.engine, bytes).map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
		let ty = component.component_type();

		let mut linker = Linker::<Host>::new(&self.engine);
		wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|e| Error::Invalid(e.to_string()))?;

		let mut deps = Vec::new();
		for (import, item) in ty.imports(&self.engine) {
			if import.starts_with("wasi:") {
				continue;
			}
			let unresolved = || Error::UnresolvedImport { component: name.to_string(), import: import.to_string() };
			let ComponentItem::ComponentInstance(inst) = item.ty else {
				return Err(Error::Unsupported(format!("{name}: import {import} is not an interface")));
			};
			let wanted = InterfaceName::parse(import)?;

			// Host interfaces first, then the most recently loaded component exporting it.
			if let Some((_, funcs)) = host.iter().find(|(n, _)| wanted.accepts(n)) {
				let mut li = linker.instance(import).map_err(|e| Error::Invalid(e.to_string()))?;
				for (fname, export) in inst.exports(&self.engine) {
					match export.ty {
						ComponentItem::ComponentFunc(_) => {}
						ComponentItem::Type(_) => continue,
						_ => return Err(Error::Unsupported(format!("{name}: {import}#{fname} (resources from the host)"))),
					}
					let f = funcs.get(fname).cloned().ok_or_else(|| Error::UnresolvedImport {
						component: name.to_string(),
						import: format!("{import}#{fname}"),
					})?;
					li.func_new(fname, move |_store, _ty, args, results| call_host(&f, args, results))
						.map_err(|e| Error::Invalid(e.to_string()))?;
				}
				continue;
			}

			let (&pid, provider) = self
				.components
				.iter()
				.rev()
				.find(|(_, c)| c.exports.iter().any(|e| wanted.accepts(e)))
				.ok_or_else(unresolved)?;
			let export_name = provider.exports.iter().find(|e| wanted.accepts(e)).unwrap().to_string();
			let mut li = linker.instance(import).map_err(|e| Error::Invalid(e.to_string()))?;
			let mut guard = lock(&provider.slot, &provider.name)?;
			let slot = &mut *guard;
			let iface_idx =
				slot.instance.get_export_index(&mut slot.store, None, &export_name).ok_or_else(unresolved)?;
			for (fname, export) in inst.exports(&self.engine) {
				match export.ty {
					ComponentItem::ComponentFunc(_) => {}
					ComponentItem::Type(_) => continue,
					_ => {
						return Err(Error::Unsupported(format!(
							"{name}: {import}#{fname} (resources across components)"
						)));
					}
				}
				let func = slot
					.instance
					.get_export_index(&mut slot.store, Some(&iface_idx), fname)
					.and_then(|i| slot.instance.get_func(&mut slot.store, i))
					.ok_or_else(|| Error::UnresolvedImport {
						component: name.to_string(),
						import: format!("{import}#{fname}"),
					})?;
				let target = provider.slot.clone();
				let pname = provider.name.clone();
				li.func_new(fname, move |_store, _ty, args, results| {
					lock(&target, &pname)
						.and_then(|mut s| s.call(func, args, results))
						.map_err(wasmtime::Error::new)
				})
				.map_err(|e| Error::Invalid(e.to_string()))?;
			}
			drop(guard);
			if !deps.contains(&pid) {
				deps.push(pid);
			}
		}

		let mut wasi = WasiCtx::builder();
		wasi.args(&config.args);
		for (k, v) in &config.env {
			wasi.env(k, v);
		}
		let stdout = output(&mut wasi, config.stdout, false);
		let stderr = output(&mut wasi, config.stderr, true);

		let mut limits = StoreLimitsBuilder::new();
		if let Some(max) = config.max_memory {
			limits = limits.memory_size(max);
		}
		let host = Host { wasi: wasi.build(), table: ResourceTable::new(), limits: limits.build() };
		let mut store = Store::new(&self.engine, host);
		store.limiter(|h| &mut h.limits);
		store.set_fuel(config.fuel.unwrap_or(u64::MAX)).map_err(|e| Error::Invalid(e.to_string()))?;
		let instance = linker.instantiate(&mut store, &component).map_err(|e| guest_error(name, e))?;

		let exports = ty
			.exports(&self.engine)
			.filter(|(_, e)| matches!(e.ty, ComponentItem::ComponentInstance(_)))
			.map(|(n, _)| InterfaceName::parse(n))
			.collect::<Result<_, _>>()?;

		let id = ComponentId(self.next_id);
		self.next_id += 1;
		let slot = Arc::new(Mutex::new(Slot { name: name.to_string(), store, instance, fuel: config.fuel }));
		self.components.insert(id, Loaded { name: name.to_string(), slot, exports, deps, stdout, stderr });
		Ok(id)
	}

	pub async fn call(&mut self, id: ComponentId, interface: &str, func: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
		let c = self.get(id)?;
		let mut guard = lock(&c.slot, &c.name)?;
		let slot = &mut *guard;
		let parent = if interface.is_empty() {
			None
		} else {
			let wanted = InterfaceName::parse(interface)?;
			let export = c
				.exports
				.iter()
				.find(|e| wanted.accepts(e))
				.ok_or_else(|| Error::NoSuchExport(format!("{}: {interface}", c.name)))?;
			slot.instance.get_export_index(&mut slot.store, None, &export.to_string())
		};
		let f = slot
			.instance
			.get_export_index(&mut slot.store, parent.as_ref(), func)
			.and_then(|i| slot.instance.get_func(&mut slot.store, i))
			.ok_or_else(|| Error::NoSuchExport(format!("{}: {interface}#{func}", c.name)))?;
		let ty = f.ty(&slot.store);
		if ty.params().len() != args.len() {
			return Err(Error::Type(format!("{interface}#{func} takes {} arguments, got {}", ty.params().len(), args.len())));
		}
		let args: Vec<WVal> = args.iter().map(to_wasmtime).collect();
		let mut results = vec![WVal::Bool(false); ty.results().len()];
		slot.call(f, &args, &mut results)?;
		results.iter().map(from_wasmtime).collect()
	}

	pub fn unload(&mut self, id: ComponentId) -> Result<(), Error> {
		self.components.remove(&id).map(drop).ok_or(Error::NoSuchComponent(id))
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
		let pipe = if stderr { &c.stderr } else { &c.stdout };
		Ok(pipe.as_ref().map(|p| String::from_utf8_lossy(&p.contents()).into_owned()).unwrap_or_default())
	}

	fn get(&self, id: ComponentId) -> Result<&Loaded, Error> {
		self.components.get(&id).ok_or(Error::NoSuchComponent(id))
	}
}

fn output(wasi: &mut wasmtime_wasi::WasiCtxBuilder, out: Output, stderr: bool) -> Option<MemoryOutputPipe> {
	match (out, stderr) {
		(Output::Discard, _) => None,
		(Output::Inherit, false) => {
			wasi.inherit_stdout();
			None
		}
		(Output::Inherit, true) => {
			wasi.inherit_stderr();
			None
		}
		(Output::Capture, _) => {
			let pipe = MemoryOutputPipe::new(CAPTURE_LIMIT);
			if stderr {
				wasi.stderr(pipe.clone());
			} else {
				wasi.stdout(pipe.clone());
			}
			Some(pipe)
		}
	}
}

fn call_host(f: &HostFn, args: &[WVal], results: &mut [WVal]) -> wasmtime::Result<()> {
	let args = args.iter().map(from_wasmtime).collect::<Result<Vec<_>, _>>().map_err(wasmtime::Error::new)?;
	let out = f(&args).map_err(|m| wasmtime::Error::new(Error::Host(m)))?;
	if out.len() != results.len() {
		return Err(wasmtime::Error::new(Error::Type(format!(
			"host function returned {} values, expected {}",
			out.len(),
			results.len()
		))));
	}
	for (r, v) in results.iter_mut().zip(&out) {
		*r = to_wasmtime(v);
	}
	Ok(())
}

/// Maps an error from inside a guest call. Errors raised by our own host functions (and by
/// nested calls into other components) come back out unchanged.
fn guest_error(name: &str, e: wasmtime::Error) -> Error {
	if let Some(exit) = e.downcast_ref::<I32Exit>() {
		return Error::Exit(exit.0);
	}
	if e.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
		return Error::OutOfFuel;
	}
	match e.downcast::<Error>() {
		Ok(inner) => inner,
		// A wasm trap, or a value that didn't match the function's type.
		Err(e) if e.is::<Trap>() => Error::Trap(format!("{name}: {e:?}")),
		Err(e) => Error::Type(format!("{name}: {e}")),
	}
}

fn to_wasmtime(v: &Val) -> WVal {
	let opt = |o: &Option<Box<Val>>| o.as_ref().map(|v| Box::new(to_wasmtime(v)));
	match v {
		Val::Bool(x) => WVal::Bool(*x),
		Val::S8(x) => WVal::S8(*x),
		Val::U8(x) => WVal::U8(*x),
		Val::S16(x) => WVal::S16(*x),
		Val::U16(x) => WVal::U16(*x),
		Val::S32(x) => WVal::S32(*x),
		Val::U32(x) => WVal::U32(*x),
		Val::S64(x) => WVal::S64(*x),
		Val::U64(x) => WVal::U64(*x),
		Val::F32(x) => WVal::Float32(*x),
		Val::F64(x) => WVal::Float64(*x),
		Val::Char(x) => WVal::Char(*x),
		Val::String(x) => WVal::String(x.clone()),
		Val::List(xs) => WVal::List(xs.iter().map(to_wasmtime).collect()),
		Val::Record(fs) => WVal::Record(fs.iter().map(|(n, v)| (n.clone(), to_wasmtime(v))).collect()),
		Val::Tuple(xs) => WVal::Tuple(xs.iter().map(to_wasmtime).collect()),
		Val::Variant(n, p) => WVal::Variant(n.clone(), opt(p)),
		Val::Enum(n) => WVal::Enum(n.clone()),
		Val::Option(o) => WVal::Option(opt(o)),
		Val::Result(Ok(o)) => WVal::Result(Ok(opt(o))),
		Val::Result(Err(o)) => WVal::Result(Err(opt(o))),
		Val::Flags(fs) => WVal::Flags(fs.clone()),
	}
}

fn from_wasmtime(v: &WVal) -> Result<Val, Error> {
	let opt = |o: &Option<Box<WVal>>| -> Result<_, Error> {
		Ok(match o {
			Some(v) => Some(Box::new(from_wasmtime(v)?)),
			None => None,
		})
	};
	let list = |xs: &[WVal]| xs.iter().map(from_wasmtime).collect::<Result<Vec<_>, _>>();
	Ok(match v {
		WVal::Bool(x) => Val::Bool(*x),
		WVal::S8(x) => Val::S8(*x),
		WVal::U8(x) => Val::U8(*x),
		WVal::S16(x) => Val::S16(*x),
		WVal::U16(x) => Val::U16(*x),
		WVal::S32(x) => Val::S32(*x),
		WVal::U32(x) => Val::U32(*x),
		WVal::S64(x) => Val::S64(*x),
		WVal::U64(x) => Val::U64(*x),
		WVal::Float32(x) => Val::F32(*x),
		WVal::Float64(x) => Val::F64(*x),
		WVal::Char(x) => Val::Char(*x),
		WVal::String(x) => Val::String(x.clone()),
		WVal::List(xs) | WVal::FixedLengthList(xs) => Val::List(list(xs)?),
		WVal::Map(kv) => Val::List(
			kv.iter()
				.map(|(k, v)| Ok(Val::Tuple(vec![from_wasmtime(k)?, from_wasmtime(v)?])))
				.collect::<Result<_, Error>>()?,
		),
		WVal::Record(fs) => {
			Val::Record(fs.iter().map(|(n, v)| Ok((n.clone(), from_wasmtime(v)?))).collect::<Result<_, Error>>()?)
		}
		WVal::Tuple(xs) => Val::Tuple(list(xs)?),
		WVal::Variant(n, p) => Val::Variant(n.clone(), opt(p)?),
		WVal::Enum(n) => Val::Enum(n.clone()),
		WVal::Option(o) => Val::Option(opt(o)?),
		WVal::Result(Ok(o)) => Val::Result(Ok(opt(o)?)),
		WVal::Result(Err(o)) => Val::Result(Err(opt(o)?)),
		WVal::Flags(fs) => Val::Flags(fs.clone()),
		WVal::Resource(_) | WVal::Future(_) | WVal::Stream(_) | WVal::ErrorContext(_) => {
			return Err(Error::Unsupported("resources, futures and streams as values".into()));
		}
	})
}
