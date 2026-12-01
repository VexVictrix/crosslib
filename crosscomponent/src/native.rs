//! Native backend: wasmtime, one `Store` per component so components can be unloaded one
//! at a time. Calls between components go through host functions that forward the values
//! from one store to the other.
//!
//! Resources can't cross stores, so a component that imports another's resource type gets
//! a *proxy* type instead (`ResourceType::host_dynamic(key)`). Its handles index the
//! store's proxy table, whose entries hold the owner component's `ResourceAny`. Values are
//! translated on every cross-component call (see `Mover`).

#[path = "native_fast.rs"]
mod fast;

use std::cell::RefCell;
use crate::{ComponentId, HostFunc, Config, DropFn, Error, HostDefs, InterfaceName, Output, Resource, Val};
use std::{
	collections::{BTreeMap, HashMap, VecDeque},
	sync::{Arc, Mutex, TryLockError},
};
use wasmtime::{
	AsContextMut, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap,
	component::{
		Component, Func, Instance, Linker, Resource as WResource, ResourceAny, ResourceDynamic, ResourceType, Val as WVal,
		types::{ComponentItem, Type as WType},
	},
};
use std::time::{Duration, Instant};
use wasmtime_wasi::{
	HostMonotonicClock, I32Exit, ResourceTable, WasiCtx, WasiCtxView, WasiView,
	p2::{DynPollable, Pollable, pipe::MemoryOutputPipe},
};

/// Captured output is capped at this many bytes per stream.
const CAPTURE_LIMIT: usize = 1 << 20;

struct Host {
	wasi: WasiCtx,
	table: ResourceTable,
	limits: StoreLimits,
	/// Proxy handle rep -> the resource it stands for.
	proxies: HashMap<u32, Handle>,
	next_rep: u32,
	/// Owned handles to host resources in this store: (key, rep) -> count. Dropped when
	/// the component is unloaded.
	held: HashMap<(u32, u32), u32>,
	/// Where this store's WASI monotonic clock counts from.
	started: Instant,
	/// When the current call runs out of time (`Config::timeout`).
	deadline: Option<Instant>,
}

impl Host {
	/// A WASI pollable that is ready after `wait`. A wait that would end after the current
	/// call's deadline stops the call now, as a timeout: the guest couldn't finish in time.
	fn sleep(&mut self, wait: Duration) -> wasmtime::Result<WResource<DynPollable>> {
		if let Some(d) = self.deadline
			&& Instant::now() + wait > d
		{
			return Err(wasmtime::Error::new(Trap::Interrupt));
		}
		let until = tokio::time::Instant::now() + wait;
		let sleep = self.table.push(Sleep(until))?;
		wasmtime_wasi::p2::subscribe(&mut self.table, sleep)
	}

	fn insert_proxy(&mut self, h: Handle) -> u32 {
		self.next_rep = self.next_rep.wrapping_add(1);
		while self.proxies.contains_key(&self.next_rep) {
			self.next_rep = self.next_rep.wrapping_add(1);
		}
		self.proxies.insert(self.next_rep, h);
		self.next_rep
	}

	fn hold(&mut self, key: u32, rep: u32) {
		*self.held.entry((key, rep)).or_default() += 1;
	}

	fn release(&mut self, key: u32, rep: u32) {
		if let Some(n) = self.held.get_mut(&(key, rep)) {
			*n -= 1;
			if *n == 0 {
				self.held.remove(&(key, rep));
			}
		}
	}
}

/// A resource owned by component `owner`: `resource` belongs to the owner's store.
#[derive(Clone)]
struct Handle {
	owner: ComponentId,
	slot: SharedSlot,
	name: String,
	resource: ResourceAny,
	key: u32,
}

/// Drops `h` in its owner, running the owner's destructor.
fn drop_handle(h: Handle) -> Result<(), Error> {
	let mut s = lock(&h.slot, &h.name)?;
	s.enter()?;
	h.resource.resource_drop(&mut s.store).map_err(|e| guest_error(&h.name, e))
}

/// The resource types that cross stores. A type's index is its `key`: components see it as
/// `ResourceType::host_dynamic(key)`. Either a component's resource, seen by others
/// through proxies, or a resource the host defines.
#[derive(Clone, Default)]
struct Keys(Arc<Mutex<Vec<KeyEntry>>>);

#[derive(Clone)]
enum KeyEntry {
	Guest(ResourceType),
	Host(DropFn),
}

impl Keys {
	fn find(&self, ty: ResourceType, host: Option<bool>) -> Option<u32> {
		let entries = self.0.lock().unwrap();
		(0..entries.len() as u32).find(|&k| {
			ResourceType::host_dynamic(k) == ty
				&& host.is_none_or(|h| h == matches!(entries[k as usize], KeyEntry::Host(_)))
		})
	}

	/// The key, if `ty` is a proxy for a component's resource.
	fn proxy_key(&self, ty: ResourceType) -> Option<u32> {
		self.find(ty, Some(false))
	}

	/// The key, if `ty` is a host-defined resource type.
	fn host_key(&self, ty: ResourceType) -> Option<u32> {
		self.find(ty, Some(true))
	}

	/// The drop callback of host resource type `key`.
	fn host_drop(&self, key: u32) -> Option<DropFn> {
		match self.0.lock().unwrap().get(key as usize)? {
			KeyEntry::Host(f) => Some(f.clone()),
			KeyEntry::Guest(_) => None,
		}
	}

	fn define_host(&self, drop: DropFn) -> u32 {
		let mut entries = self.0.lock().unwrap();
		entries.push(KeyEntry::Host(drop));
		entries.len() as u32 - 1
	}

	/// The key for a resource type: its own if it already is one of ours (a proxy or a
	/// host type), else a new or existing key for the component's type.
	fn key_for(&self, ty: ResourceType) -> u32 {
		if let Some(k) = self.find(ty, None) {
			return k;
		}
		let mut entries = self.0.lock().unwrap();
		match entries.iter().position(|e| matches!(e, KeyEntry::Guest(t) if *t == ty)) {
			Some(i) => i as u32,
			None => {
				entries.push(KeyEntry::Guest(ty));
				entries.len() as u32 - 1
			}
		}
	}

	/// The destructor for handles of type `key` in a component's store.
	fn dtor(&self, key: u32) -> impl Fn(wasmtime::StoreContextMut<'_, Host>, u32) -> wasmtime::Result<()> + Send + Sync + 'static {
		let host = self.host_drop(key);
		move |mut store, rep| {
			match &host {
				Some(drop) => {
					store.data_mut().release(key, rep);
					drop(rep);
				}
				None => {
					if let Some(h) = store.data_mut().proxies.remove(&rep) {
						drop_handle(h).map_err(wasmtime::Error::new)?;
					}
				}
			}
			Ok(())
		}
	}
}

/// Moves values from one component's store to another's, translating resource handles:
/// a handle ends up as the owner's own `ResourceAny` in the owner's store, and as a proxy
/// everywhere else. `own` handles move (the proxy entry is taken); `borrow`s are lent,
/// through temporary proxies (`temps`) that the caller removes after the call.
struct Mover<'a, F, T> {
	from: F,
	/// Set when `from`'s own resources may be moved (results of the owner's functions).
	from_owner: Option<(ComponentId, &'a SharedSlot, &'a str)>,
	to: T,
	to_id: ComponentId,
	keys: &'a Keys,
	temps: Vec<u32>,
}

impl<F: AsContextMut<Data = Host>, T: AsContextMut<Data = Host>> Mover<'_, F, T> {
	fn vals(&mut self, xs: Vec<WVal>) -> Result<Vec<WVal>, Error> {
		xs.into_iter().map(|x| self.val(x)).collect()
	}

	fn opt(&mut self, x: Option<Box<WVal>>) -> Result<Option<Box<WVal>>, Error> {
		x.map(|x| self.val(*x).map(Box::new)).transpose()
	}

	fn val(&mut self, v: WVal) -> Result<WVal, Error> {
		Ok(match v {
			WVal::Resource(r) => WVal::Resource(self.resource(r)?),
			WVal::List(xs) => WVal::List(self.vals(xs)?),
			WVal::FixedLengthList(xs) => WVal::FixedLengthList(self.vals(xs)?),
			WVal::Tuple(xs) => WVal::Tuple(self.vals(xs)?),
			WVal::Record(fs) => {
				WVal::Record(fs.into_iter().map(|(n, v)| Ok((n, self.val(v)?))).collect::<Result<_, Error>>()?)
			}
			WVal::Map(kv) => {
				WVal::Map(kv.into_iter().map(|(k, v)| Ok((self.val(k)?, self.val(v)?))).collect::<Result<_, Error>>()?)
			}
			WVal::Variant(n, p) => WVal::Variant(n, self.opt(p)?),
			WVal::Option(p) => WVal::Option(self.opt(p)?),
			WVal::Result(Ok(p)) => WVal::Result(Ok(self.opt(p)?)),
			WVal::Result(Err(p)) => WVal::Result(Err(self.opt(p)?)),
			WVal::Future(_) | WVal::Stream(_) | WVal::ErrorContext(_) => {
				return Err(Error::Unsupported("futures and streams across components".into()));
			}
			other => other,
		})
	}

	fn resource(&mut self, r: ResourceAny) -> Result<ResourceAny, Error> {
		let ty = r.ty();
		if let Some(key) = self.keys.host_key(ty) {
			// Host resources are the same type in every store: pass the rep along.
			let d = ResourceDynamic::try_from_resource_any(r, &mut self.from).map_err(|e| Error::Trap(e.to_string()))?;
			let d = if d.owned() {
				self.from.as_context_mut().data_mut().release(key, d.rep());
				self.to.as_context_mut().data_mut().hold(key, d.rep());
				ResourceDynamic::new_own(d.rep(), key)
			} else {
				ResourceDynamic::new_borrow(d.rep(), key)
			};
			return d.try_into_resource_any(&mut self.to).map_err(|e| Error::Trap(e.to_string()));
		}
		let (handle, owned) = if let Some(key) = self.keys.proxy_key(ty) {
			let d = ResourceDynamic::try_from_resource_any(r, &mut self.from).map_err(|e| Error::Trap(e.to_string()))?;
			let mut from = self.from.as_context_mut();
			let proxies = &mut from.data_mut().proxies;
			let h = if d.owned() { proxies.remove(&d.rep()) } else { proxies.get(&d.rep()).cloned() };
			let h = h.filter(|h| h.key == key).ok_or_else(|| Error::Trap(format!("unknown resource handle {}", d.rep())))?;
			(h, d.owned())
		} else {
			let (owner, slot, name) = self.from_owner.ok_or_else(|| {
				Error::Unsupported("passing a component's own resources to a component it imports".into())
			})?;
			let key = self.keys.key_for(ty);
			(Handle { owner, slot: slot.clone(), name: name.to_string(), resource: r, key }, r.owned())
		};
		if handle.owner == self.to_id {
			return Ok(handle.resource);
		}
		let key = handle.key;
		let rep = self.to.as_context_mut().data_mut().insert_proxy(handle);
		let d = if owned {
			ResourceDynamic::new_own(rep, key)
		} else {
			self.temps.push(rep);
			ResourceDynamic::new_borrow(rep, key)
		};
		d.try_into_resource_any(&mut self.to).map_err(|e| Error::Trap(e.to_string()))
	}
}

impl WasiView for Host {
	fn ctx(&mut self) -> WasiCtxView<'_> {
		WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
	}
}

/// WASI's monotonic clock for one store: nanoseconds since the store was created.
struct Clock(Instant);

impl HostMonotonicClock for Clock {
	fn resolution(&self) -> u64 {
		1
	}

	fn now(&self) -> u64 {
		self.0.elapsed().as_nanos() as u64
	}
}

/// A WASI sleep (`subscribe-duration` / `subscribe-instant`) that ends at `.0`.
struct Sleep(tokio::time::Instant);

#[wasmtime_wasi::async_trait]
impl Pollable for Sleep {
	async fn ready(&mut self) {
		tokio::time::sleep_until(self.0).await;
	}
}

/// The version of `wasi:clocks/monotonic-clock` wasmtime-wasi defines, whose subscribe
/// functions are replaced so that a sleep past the call's deadline ends the call. If it changes, the
/// timeout scenario's sleeping guest fails.
const MONOTONIC_CLOCK: &str = "wasi:clocks/monotonic-clock@0.2.12";

/// How often the epoch advances; `Config::timeout` is counted in these ticks.
const TICK: Duration = Duration::from_millis(5);

/// Advances the engine's epoch every `TICK` until dropped.
struct Ticker(Arc<std::sync::atomic::AtomicBool>);

impl Ticker {
	fn start(engine: Engine) -> Self {
		let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
		let flag = stop.clone();
		std::thread::Builder::new()
			.name("crosscomponent-epoch".into())
			.spawn(move || {
				while !flag.load(std::sync::atomic::Ordering::Relaxed) {
					std::thread::sleep(TICK);
					engine.increment_epoch();
				}
			})
			.expect("start the epoch thread");
		Ticker(stop)
	}
}

impl Drop for Ticker {
	fn drop(&mut self) {
		self.0.store(true, std::sync::atomic::Ordering::Relaxed);
	}
}

/// Sets a store's fuel and deadline before a call from outside.
fn arm(store: &mut Store<Host>, fuel: Option<u64>, timeout: Option<Duration>) -> Result<(), Error> {
	store.set_fuel(fuel.unwrap_or(u64::MAX)).map_err(|e| Error::Invalid(e.to_string()))?;
	let ticks = timeout.map_or(u64::MAX / 2, |t| (t.as_nanos() / TICK.as_nanos()) as u64 + 1);
	store.set_epoch_deadline(ticks);
	store.data_mut().deadline = timeout.map(|t| Instant::now() + t);
	Ok(())
}

/// A component's store and instance. Locked for the duration of each call into it, which
/// is also how reentrant calls are detected.
struct Slot {
	name: String,
	store: Store<Host>,
	instance: Instance,
	fuel: Option<u64>,
	timeout: Option<Duration>,
}

impl Slot {
	/// Refuels the store and resets its deadline before a call from outside.
	fn enter(&mut self) -> Result<(), Error> {
		arm(&mut self.store, self.fuel, self.timeout)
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
	keys: Keys,
	/// Recently compiled components by hash of their bytes, newest last.
	compiled: VecDeque<(String, Component)>,
	_ticker: Ticker,
}

/// How many compiled components a runtime keeps.
const COMPILED_CACHE: usize = 32;

impl Runtime {
	pub fn new(config: Config) -> Result<Self, Error> {
		let mut c = wasmtime::Config::new();
		c.consume_fuel(true);
		c.epoch_interruption(true);
		let engine = Engine::new(&c).map_err(|e| Error::Invalid(e.to_string()))?;
		let ticker = Ticker::start(engine.clone());
		Ok(Self { engine, config, components: BTreeMap::new(), next_id: 0, keys: Keys::default(), compiled: VecDeque::new(), _ticker: ticker })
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
		let id = fixed_id.unwrap_or(ComponentId(self.next_id));
		let component = self.compile(name, bytes)?;
		let ty = component.component_type();

		let mut linker = Linker::<Host>::new(&self.engine);
		wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|e| Error::Invalid(e.to_string()))?;
		// Sleeps past the call's deadline end it (see `Host::sleep`).
		linker.allow_shadowing(true);
		let mut clock = linker.instance(MONOTONIC_CLOCK).map_err(|e| Error::Invalid(e.to_string()))?;
		clock
			.func_wrap("subscribe-duration", |mut store: wasmtime::StoreContextMut<'_, Host>, (ns,): (u64,)| {
				Ok((store.data_mut().sleep(Duration::from_nanos(ns))?,))
			})
			.and_then(|_| {
				clock.func_wrap("subscribe-instant", |mut store: wasmtime::StoreContextMut<'_, Host>, (when,): (u64,)| {
					let host = store.data_mut();
					let now = host.started.elapsed().as_nanos() as u64;
					Ok((host.sleep(Duration::from_nanos(when.saturating_sub(now)))?,))
				})
			})
			.map_err(|e| Error::Invalid(e.to_string()))?;
		linker.allow_shadowing(false);

		let mut deps = Vec::new();
		// The component's view of each imported resource type -> the key it was linked to,
		// so types an interface `use`s from another import link to the same key.
		let mut linked: Vec<(ResourceType, u32)> = Vec::new();
		for (import, item) in ty.imports(&self.engine) {
			if import.starts_with("wasi:") {
				continue;
			}
			let unresolved = || Error::UnresolvedImport { component: name.to_string(), import: import.to_string() };
			let inst = match item.ty {
				ComponentItem::ComponentInstance(inst) => inst,
				// A function imported at the top level of the world: from the host's `""` interface.
				ComponentItem::ComponentFunc(fty) => {
					let f = host
						.interface(&InterfaceName::parse("")?)
						.and_then(|i| i.func(import))
						.ok_or_else(unresolved)?;
					if let Some(shape) = fast::Shape::of(&fty) {
						fast::define_host(&mut linker.root(), import, &shape, f, id)?;
						continue;
					}
					let keys = self.keys.clone();
					linker
						.root()
						.func_new(import, move |mut store, ty, args, results| call_host(&f, &mut store, id, &keys, &ty, args, results))
						.map_err(|e| Error::Invalid(e.to_string()))?;
					continue;
				}
				_ => return Err(Error::Unsupported(format!("{name}: import {import} is not an interface or function"))),
			};
			let wanted = InterfaceName::parse(import)?;

			// Host interfaces first, then the most recently loaded component exporting it.
			if let Some(iface) = host.interface(&wanted) {
				let mut li = linker.instance(import).map_err(|e| Error::Invalid(e.to_string()))?;
				for (fname, export) in inst.exports(&self.engine) {
					let missing =
						|| Error::UnresolvedImport { component: name.to_string(), import: format!("{import}#{fname}") };
					let fty = match export.ty {
						ComponentItem::ComponentFunc(fty) => fty,
						ComponentItem::Resource(rt) => {
							// The host's own type, or one `use`d from another import (a
							// component's resource, linked earlier).
							let key = match iface.resource(fname) {
								Some(t) => t.0,
								None => linked.iter().find(|(t, _)| *t == rt).ok_or_else(missing)?.1,
							};
							linked.push((rt, key));
							li.resource(fname, ResourceType::host_dynamic(key), self.keys.dtor(key))
								.map_err(|e| Error::Invalid(e.to_string()))?;
							continue;
						}
						ComponentItem::Type(_) => continue,
						_ => return Err(Error::Unsupported(format!("{name}: import {import}#{fname}"))),
					};
					let f = iface.func(fname).ok_or_else(missing)?;
					if let Some(shape) = fast::Shape::of(&fty) {
						fast::define_host(&mut li, fname, &shape, f, id)?;
						continue;
					}
					let keys = self.keys.clone();
					li.func_new(fname, move |mut store, ty, args, results| call_host(&f, &mut store, id, &keys, &ty, args, results))
						.map_err(|e| Error::Invalid(e.to_string()))?;
				}
				continue;
			}

			let (&pid, provider) = self
				.components
				.iter()
				.rev()
				.filter(|(_, c)| c.exports.iter().any(|e| wanted.accepts(e)))
				.find(|(_, c)| host.provider(&wanted).is_none_or(|p| p == c.name))
				.ok_or_else(unresolved)?;
			let export_name = provider.exports.iter().find(|e| wanted.accepts(e)).unwrap().to_string();
			let mut li = linker.instance(import).map_err(|e| Error::Invalid(e.to_string()))?;
			let mut guard = lock(&provider.slot, &provider.name)?;
			let slot = &mut *guard;
			let iface_idx =
				slot.instance.get_export_index(&mut slot.store, None, &export_name).ok_or_else(unresolved)?;
			for (fname, export) in inst.exports(&self.engine) {
				let missing = || Error::UnresolvedImport { component: name.to_string(), import: format!("{import}#{fname}") };
				let index = slot.instance.get_export_index(&mut slot.store, Some(&iface_idx), fname).ok_or_else(missing)?;
				match export.ty {
					ComponentItem::ComponentFunc(_) => {}
					ComponentItem::Resource(rt) => {
						// The provider's resource type (a proxy type, if it is a third component's).
						let key = self.keys.key_for(slot.instance.get_resource(&mut slot.store, index).ok_or_else(missing)?);
						linked.push((rt, key));
						li.resource(fname, ResourceType::host_dynamic(key), self.keys.dtor(key))
							.map_err(|e| Error::Invalid(e.to_string()))?;
						continue;
					}
					ComponentItem::Type(_) => continue,
					_ => return Err(Error::Unsupported(format!("{name}: import {import}#{fname}"))),
				}
				let func = slot.instance.get_func(&mut slot.store, index).ok_or_else(missing)?;
				let target = provider.slot.clone();
				let pname = provider.name.clone();
				let keys = self.keys.clone();
				li.func_new(fname, move |mut store, _ty, args, results| {
					forward(&mut store, id, &target, pid, &pname, &keys, func, args, results).map_err(wasmtime::Error::new)
				})
				.map_err(|e| Error::Invalid(e.to_string()))?;
			}
			drop(guard);
			if !deps.contains(&pid) {
				deps.push(pid);
			}
		}

		let started = Instant::now();
		let mut wasi = WasiCtx::builder();
		wasi.monotonic_clock(Clock(started));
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
		let host = Host {
			wasi: wasi.build(),
			table: ResourceTable::new(),
			limits: limits.build(),
			proxies: HashMap::new(),
			next_rep: 0,
			held: HashMap::new(),
			started,
			deadline: None,
		};
		let mut store = Store::new(&self.engine, host);
		store.limiter(|h| &mut h.limits);
		store.epoch_deadline_trap();
		arm(&mut store, config.fuel, config.timeout)?;
		let instance = linker.instantiate(&mut store, &component).map_err(|e| guest_error(name, e))?;

		let exports = ty
			.exports(&self.engine)
			.filter(|(_, e)| matches!(e.ty, ComponentItem::ComponentInstance(_)))
			.map(|(n, _)| InterfaceName::parse(n))
			.collect::<Result<_, _>>()?;

		if fixed_id.is_none() {
			self.next_id += 1;
		}
		let slot = Arc::new(Mutex::new(Slot { name: name.to_string(), store, instance, fuel: config.fuel, timeout: config.timeout }));
		self.components.insert(id, Loaded { name: name.to_string(), slot, exports, deps, stdout, stderr });
		Ok(id)
	}

	/// Calls into component `id`. Takes the runtime only briefly, not while the guest runs,
	/// so an async host function can call in again (`Caller`).
	pub async fn call(rt: &RefCell<Self>, id: ComponentId, interface: &str, func: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
		let (shared, name, exports, keys) = {
			let rt = rt.try_borrow().map_err(|_| busy())?;
			let c = rt.get(id)?;
			(c.slot.clone(), c.name.clone(), c.exports.clone(), rt.keys.clone())
		};
		let mut guard = lock(&shared, &name)?;
		let slot = &mut *guard;
		let parent = if interface.is_empty() {
			None
		} else {
			let wanted = InterfaceName::parse(interface)?;
			let export = exports
				.iter()
				.find(|e| wanted.accepts(e))
				.ok_or_else(|| Error::NoSuchExport(format!("{name}: {interface}")))?;
			slot.instance.get_export_index(&mut slot.store, None, &export.to_string())
		};
		let f = slot
			.instance
			.get_export_index(&mut slot.store, parent.as_ref(), func)
			.and_then(|i| slot.instance.get_func(&mut slot.store, i))
			.ok_or_else(|| Error::NoSuchExport(format!("{name}: {interface}#{func}")))?;
		let ty = f.ty(&slot.store);
		if ty.params().len() != args.len() {
			return Err(Error::Type(format!("{interface}#{func} takes {} arguments, got {}", ty.params().len(), args.len())));
		}
		if let Some(shape) = fast::Shape::of(&ty) {
			return fast::call(slot, f, &shape, args);
		}
		let mut conv = Conv::new(&keys, id, Some((&shared, &name)));
		let args = args.iter().map(|v| conv.lower(v, &mut slot.store)).collect::<Result<Vec<_>, _>>();
		let mut results = vec![WVal::Bool(false); ty.results().len()];
		let called = args.and_then(|args| slot.call(f, &args, &mut results));
		for rep in std::mem::take(&mut conv.temps) {
			slot.store.data_mut().proxies.remove(&rep);
		}
		called?;
		results.into_iter().zip(ty.results()).map(|(v, t)| conv.lift(v, &t, &mut slot.store)).collect()
	}

	/// Unloads `id`, first dropping (in their owners) the resources it still holds.
	pub fn unload(&mut self, id: ComponentId) -> Result<(), Error> {
		let c = self.components.remove(&id).ok_or(Error::NoSuchComponent(id))?;
		let (proxies, held): (Vec<Handle>, Vec<_>) = {
			let mut slot = lock(&c.slot, &c.name)?;
			let host = slot.store.data_mut();
			(host.proxies.drain().map(|(_, h)| h).collect(), host.held.drain().collect())
		};
		for h in proxies {
			// The owner may trap in its destructor; the component is gone either way.
			let _ = drop_handle(h);
		}
		for ((key, rep), count) in held {
			if let Some(drop) = self.keys.host_drop(key) {
				(0..count).for_each(|_| drop(rep));
			}
		}
		Ok(())
	}

	/// Compiles `bytes`, or reuses the compiled component for the same bytes.
	fn compile(&mut self, name: &str, bytes: &[u8]) -> Result<Component, Error> {
		if crate::pretranspiled::is(bytes) {
			return Err(Error::Invalid(format!("{name}: pre-transpiled for browsers; natively, load the component itself")));
		}
		let key = crate::sha256_hex(bytes);
		if let Some((_, c)) = self.compiled.iter().find(|(k, _)| *k == key) {
			return Ok(c.clone());
		}
		let component = Component::new(&self.engine, bytes).map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
		if self.compiled.len() == COMPILED_CACHE {
			self.compiled.pop_front();
		}
		self.compiled.push_back((key, component.clone()));
		Ok(component)
	}

	pub fn define_resource(&mut self, drop: DropFn) -> crate::ResourceType {
		crate::ResourceType(self.keys.define_host(drop))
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

/// Calls `func` of component `pid` on behalf of component `cid` (whose store is `store`),
/// moving the arguments and results between the two stores.
#[allow(clippy::too_many_arguments)]
fn forward(
	store: &mut wasmtime::StoreContextMut<'_, Host>,
	cid: ComponentId,
	target: &SharedSlot,
	pid: ComponentId,
	pname: &str,
	keys: &Keys,
	func: Func,
	args: &[WVal],
	results: &mut [WVal],
) -> Result<(), Error> {
	let mut guard = lock(target, pname)?;
	let slot = &mut *guard;
	let mut m = Mover { from: &mut *store, from_owner: None, to: &mut slot.store, to_id: pid, keys, temps: Vec::new() };
	let args = args.iter().cloned().map(|v| m.val(v)).collect::<Result<Vec<_>, _>>();
	let temps = std::mem::take(&mut m.temps);
	let mut out = vec![WVal::Bool(false); results.len()];
	let call = args.and_then(|args| slot.call(func, &args, &mut out));
	for rep in temps {
		slot.store.data_mut().proxies.remove(&rep);
	}
	call?;
	let mut m = Mover {
		from: &mut slot.store,
		from_owner: Some((pid, target, pname)),
		to: &mut *store,
		to_id: cid,
		keys,
		temps: Vec::new(),
	};
	for (r, v) in results.iter_mut().zip(out) {
		*r = m.val(v)?;
	}
	Ok(())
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

/// A nested call (`Caller`) while the runtime is busy loading or unloading.
fn busy() -> Error {
	Error::Reentrant("the runtime is busy (loading or unloading)".into())
}

/// Calls host function `f` for component `id`, whose store is `store`.
fn call_host(
	f: &HostFunc,
	store: &mut wasmtime::StoreContextMut<'_, Host>,
	id: ComponentId,
	keys: &Keys,
	ty: &wasmtime::component::types::ComponentFunc,
	args: &[WVal],
	results: &mut [WVal],
) -> wasmtime::Result<()> {
	let mut conv = Conv::new(keys, id, None);
	let mut run = || -> Result<(), Error> {
		let conv = &mut conv;
		let args = args
			.iter()
			.zip(ty.params())
			.map(|(v, (_, t))| conv.lift(v.clone(), &t, &mut *store))
			.collect::<Result<Vec<_>, _>>()?;
		let out = invoke_host(f, &mut *store, id, args)?;
		if out.len() != results.len() {
			return Err(Error::Type(format!("host function returned {} values, expected {}", out.len(), results.len())));
		}
		for (r, v) in results.iter_mut().zip(&out) {
			*r = conv.lower(v, &mut *store)?;
		}
		Ok(())
	};
	let r = run();
	// Borrowed handles only last for the call.
	for held in conv.lent {
		held.0.lock().unwrap_or_else(|p| p.into_inner()).take();
	}
	r.map_err(wasmtime::Error::new)
}

/// Runs host function `f` for component `id`: an async one to completion, or until the
/// call's deadline.
fn invoke_host(f: &HostFunc, store: &mut wasmtime::StoreContextMut<'_, Host>, id: ComponentId, args: Vec<Val>) -> Result<Vec<Val>, Error> {
	match f {
		HostFunc::Sync(f) => f(id, &args).map_err(Error::Host),
		HostFunc::Async(f) => {
			let deadline = store.data().deadline;
			block_on_until(f(id, args), deadline).ok_or(Error::Timeout)?.map_err(Error::Host)
		}
	}
}

/// Runs `fut` to completion on this thread, or gives up (`None`) at `deadline`.
fn block_on_until<T>(fut: impl std::future::Future<Output = T>, deadline: Option<Instant>) -> Option<T> {
	use std::task::{Context, Poll, Wake, Waker};
	struct Unpark(std::thread::Thread);
	impl Wake for Unpark {
		fn wake(self: Arc<Self>) {
			self.0.unpark();
		}
	}
	let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
	let mut cx = Context::from_waker(&waker);
	let mut fut = std::pin::pin!(fut);
	loop {
		if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
			return Some(v);
		}
		match deadline {
			None => std::thread::park(),
			Some(d) => {
				let now = Instant::now();
				if now >= d {
					return None;
				}
				std::thread::park_timeout(d - now);
			}
		}
	}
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
	if e.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
		return Error::Timeout;
	}
	match e.downcast::<Error>() {
		Ok(inner) => inner,
		// A wasm trap, or a value that didn't match the function's type.
		Err(e) if e.is::<Trap>() => Error::Trap(format!("{name}: {e:?}")),
		Err(e) => Error::Type(format!("{name}: {e}")),
	}
}

/// Converts values between `Val` and one component's store: for `Runtime::call`, or for a
/// host function the component calls.
struct Conv<'a> {
	keys: &'a Keys,
	/// The component whose store the values are in.
	id: ComponentId,
	/// Its slot and name, when converting for `Runtime::call`: its own resources can then
	/// move to the host. (A component can only pass a host function resources it imports.)
	slot: Option<(&'a SharedSlot, &'a str)>,
	/// Temporary proxies lent as `borrow`s, removed after the call.
	temps: Vec<u32>,
	/// Borrowed handles given to a host function, emptied when it returns.
	lent: Vec<HeldRef>,
}

impl<'a> Conv<'a> {
	fn new(keys: &'a Keys, id: ComponentId, slot: Option<(&'a SharedSlot, &'a str)>) -> Self {
		Conv { keys, id, slot, temps: Vec::new(), lent: Vec::new() }
	}

	fn lower(&mut self, v: &Val, store: &mut impl AsContextMut<Data = Host>) -> Result<WVal, Error> {
		let mut list = |xs: &[Val], store: &mut _| xs.iter().map(|x| self.lower(x, store)).collect::<Result<Vec<_>, _>>();
		Ok(match v {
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
			Val::Bytes(b) => WVal::List(b.iter().map(|&x| WVal::U8(x)).collect()),
			Val::List(xs) => WVal::List(list(xs, store)?),
			Val::Tuple(xs) => WVal::Tuple(list(xs, store)?),
			Val::Record(fs) => WVal::Record(
				fs.iter().map(|(n, v)| Ok((n.clone(), self.lower(v, store)?))).collect::<Result<_, Error>>()?,
			),
			Val::Variant(n, p) => WVal::Variant(n.clone(), self.opt_lower(p, store)?),
			Val::Enum(n) => WVal::Enum(n.clone()),
			Val::Option(o) => WVal::Option(self.opt_lower(o, store)?),
			Val::Result(Ok(o)) => WVal::Result(Ok(self.opt_lower(o, store)?)),
			Val::Result(Err(o)) => WVal::Result(Err(self.opt_lower(o, store)?)),
			Val::Flags(fs) => WVal::Flags(fs.clone()),
			Val::Resource(r) => WVal::Resource(self.resource_lower(r, store)?),
		})
	}

	fn opt_lower(&mut self, o: &Option<Box<Val>>, store: &mut impl AsContextMut<Data = Host>) -> Result<Option<Box<WVal>>, Error> {
		o.as_ref().map(|v| self.lower(v, store).map(Box::new)).transpose()
	}

	fn resource_lower(&mut self, r: &Resource, store: &mut impl AsContextMut<Data = Host>) -> Result<ResourceAny, Error> {
		let key = r.ty.0;
		let Some(held) = &r.held else {
			self.keys.host_drop(key).ok_or_else(|| Error::Type(format!("unknown resource type {key}")))?;
			let d = if r.owned {
				store.as_context_mut().data_mut().hold(key, r.rep);
				ResourceDynamic::new_own(r.rep, key)
			} else {
				ResourceDynamic::new_borrow(r.rep, key)
			};
			return d.try_into_resource_any(store).map_err(|e| Error::Type(e.to_string()));
		};
		let mut slot = held.0.lock().unwrap();
		let handle = if r.owned { slot.take() } else { slot.clone() };
		let handle = handle.ok_or_else(|| Error::Type(format!("{r:?} was given away, or was a borrow that ended")))?;
		drop(slot);
		if handle.owner == self.id {
			return Ok(handle.resource);
		}
		let rep = store.as_context_mut().data_mut().insert_proxy(handle);
		let d = if r.owned {
			ResourceDynamic::new_own(rep, key)
		} else {
			self.temps.push(rep);
			ResourceDynamic::new_borrow(rep, key)
		};
		d.try_into_resource_any(store).map_err(|e| Error::Type(e.to_string()))
	}

	/// Lifts `v`, of type `ty`. The type tells `list<u8>` apart, which becomes `Val::Bytes`
	/// (even when empty).
	fn lift(&mut self, v: WVal, ty: &WType, store: &mut impl AsContextMut<Data = Host>) -> Result<Val, Error> {
		let mismatch = || Error::Trap(format!("value doesn't match its type {ty:?}"));
		Ok(match (v, ty) {
			(WVal::Bool(x), _) => Val::Bool(x),
			(WVal::S8(x), _) => Val::S8(x),
			(WVal::U8(x), _) => Val::U8(x),
			(WVal::S16(x), _) => Val::S16(x),
			(WVal::U16(x), _) => Val::U16(x),
			(WVal::S32(x), _) => Val::S32(x),
			(WVal::U32(x), _) => Val::U32(x),
			(WVal::S64(x), _) => Val::S64(x),
			(WVal::U64(x), _) => Val::U64(x),
			(WVal::Float32(x), _) => Val::F32(x),
			(WVal::Float64(x), _) => Val::F64(x),
			(WVal::Char(x), _) => Val::Char(x),
			(WVal::String(x), _) => Val::String(x),
			(WVal::List(xs), WType::List(l)) => {
				let elem = l.ty();
				if matches!(elem, WType::U8) {
					Val::Bytes(xs.into_iter().map(|x| match x { WVal::U8(b) => Ok(b), _ => Err(mismatch()) }).collect::<Result<_, _>>()?)
				} else {
					Val::List(xs.into_iter().map(|x| self.lift(x, &elem, store)).collect::<Result<_, _>>()?)
				}
			}
			(WVal::FixedLengthList(xs), WType::FixedLengthList(l)) => {
				let elem = l.ty();
				Val::List(xs.into_iter().map(|x| self.lift(x, &elem, store)).collect::<Result<_, _>>()?)
			}
			(WVal::Tuple(xs), WType::Tuple(t)) => {
				Val::Tuple(xs.into_iter().zip(t.types()).map(|(x, t)| self.lift(x, &t, store)).collect::<Result<_, _>>()?)
			}
			(WVal::Map(kv), WType::Map(m)) => {
				let (kt, vt) = (m.key(), m.value());
				Val::List(
					kv.into_iter()
						.map(|(k, v)| Ok(Val::Tuple(vec![self.lift(k, &kt, store)?, self.lift(v, &vt, store)?])))
						.collect::<Result<_, Error>>()?,
				)
			}
			(WVal::Record(fs), WType::Record(r)) => Val::Record(
				fs.into_iter().zip(r.fields()).map(|((n, v), f)| Ok((n, self.lift(v, &f.ty, store)?))).collect::<Result<_, Error>>()?,
			),
			(WVal::Variant(n, p), WType::Variant(t)) => {
				let case = t.cases().find(|c| c.name == n).ok_or_else(mismatch)?.ty;
				Val::Variant(n, self.opt_lift(p, case.as_ref(), store)?)
			}
			(WVal::Enum(n), _) => Val::Enum(n),
			(WVal::Option(o), WType::Option(t)) => Val::Option(self.opt_lift(o, Some(&t.ty()), store)?),
			(WVal::Result(Ok(o)), WType::Result(t)) => Val::Result(Ok(self.opt_lift(o, t.ok().as_ref(), store)?)),
			(WVal::Result(Err(o)), WType::Result(t)) => Val::Result(Err(self.opt_lift(o, t.err().as_ref(), store)?)),
			(WVal::Flags(fs), _) => Val::Flags(fs),
			(WVal::Resource(r), _) => Val::Resource(self.resource_lift(r, store)?),
			(WVal::Future(_) | WVal::Stream(_) | WVal::ErrorContext(_), _) => {
				return Err(Error::Unsupported("futures and streams as values".into()));
			}
			_ => return Err(mismatch()),
		})
	}

	fn opt_lift(
		&mut self,
		o: Option<Box<WVal>>,
		ty: Option<&WType>,
		store: &mut impl AsContextMut<Data = Host>,
	) -> Result<Option<Box<Val>>, Error> {
		match (o, ty) {
			(None, _) => Ok(None),
			(Some(v), Some(t)) => Ok(Some(Box::new(self.lift(*v, t, store)?))),
			(Some(_), None) => Err(Error::Trap("a payload where the type has none".into())),
		}
	}

	fn resource_lift(&mut self, r: ResourceAny, store: &mut impl AsContextMut<Data = Host>) -> Result<Resource, Error> {
		let ty = r.ty();
		if let Some(key) = self.keys.host_key(ty) {
			let d = ResourceDynamic::try_from_resource_any(r, &mut *store).map_err(|e| Error::Type(e.to_string()))?;
			if d.owned() {
				// The handle leaves the component: the host owns it now.
				store.as_context_mut().data_mut().release(key, d.rep());
			}
			return Ok(Resource::host(crate::ResourceType(key), d.rep(), d.owned()));
		}
		let (handle, owned) = if let Some(key) = self.keys.proxy_key(ty) {
			// A resource of another component, which this one held through a proxy.
			let d = ResourceDynamic::try_from_resource_any(r, &mut *store).map_err(|e| Error::Trap(e.to_string()))?;
			if !d.owned() && self.slot.is_some() {
				return Err(Error::Type("a component returned a borrowed handle".into()));
			}
			let mut store = store.as_context_mut();
			let proxies = &mut store.data_mut().proxies;
			let h = if d.owned() { proxies.remove(&d.rep()) } else { proxies.get(&d.rep()).cloned() };
			let h = h.filter(|h| h.key == key).ok_or_else(|| Error::Trap(format!("unknown resource handle {}", d.rep())))?;
			(h, d.owned())
		} else {
			// One of the component's own resources, returned by `Runtime::call`.
			let (slot, name) = self.slot.ok_or_else(|| {
				Error::Unsupported("a component passing its own resources to a host function".into())
			})?;
			let key = self.keys.key_for(ty);
			(Handle { owner: self.id, slot: slot.clone(), name: name.to_string(), resource: r, key }, true)
		};
		let ty = crate::ResourceType(handle.key);
		let held = Arc::new(Held(Mutex::new(Some(handle))));
		let r = Resource::held(ty, held.clone());
		if owned {
			return Ok(r);
		}
		// Lent to a host function for the duration of the call (see `call_host`).
		self.lent.push(held);
		Ok(r.borrow())
	}
}

/// A component-defined resource held by the host. Dropped in its owner with the last clone
/// of its `Resource`; `None` once given away.
pub struct Held(Mutex<Option<Handle>>);

pub type HeldRef = Arc<Held>;

impl Drop for Held {
	fn drop(&mut self) {
		if let Some(h) = self.0.get_mut().unwrap_or_else(|p| p.into_inner()).take() {
			// The owner may trap in its destructor, or be busy; then it leaks.
			let _ = drop_handle(h);
		}
	}
}
