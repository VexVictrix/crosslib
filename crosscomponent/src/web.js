// JavaScript half of crosscomponent's browser backend (see web.rs).

/** Imports generated JavaScript source as an ES module. */
export async function importSource(source) {
	const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
	try {
		return await import(url);
	} finally {
		URL.revokeObjectURL(url);
	}
}

/** Imports `@bytecodealliance/preview2-shim`'s browser entry point (dist/browser/index.js). */
export async function importUrl(url) {
	return await import(url);
}

/**
 * Instantiates a transpiled component. `files` maps core module names to their bytes.
 * Metered core modules export a fuel global, collected in `state.fuelGlobals`.
 */
export async function instantiate(module, files, imports, state) {
	const cache = new Map();
	const getCoreModule = (name) => {
		if (!cache.has(name)) {
			const bytes = files.get(name);
			if (!bytes) throw new Error(`missing core module ${name}`);
			cache.set(name, WebAssembly.compile(bytes));
		}
		return cache.get(name);
	};
	const instantiateCore = async (m, imp) => {
		// Modules with time checks import `crosscomponent.check` (see limits.rs).
		const holder = {};
		const check = () => {
			if (holder.ticks) holder.ticks.value = TICK_INTERVAL;
			if (state.deadline !== null && performance.now() > state.deadline) {
				state.timedOut = true;
				return 1;
			}
			return 0;
		};
		const instance = await WebAssembly.instantiate(m, { ...(imp ?? {}), crosscomponent: { check } });
		const fuel = instance.exports["crosscomponent:fuel"];
		if (fuel) state.fuelGlobals.push(fuel);
		const ticks = instance.exports["crosscomponent:ticks"];
		if (ticks) {
			holder.ticks = ticks;
			state.ticks.push(ticks);
		}
		return instance;
	};
	arm(state);
	try {
		return await module.instantiate(getCoreModule, imports, instantiateCore);
	} catch (e) {
		markFuel(state, e);
		throw e;
	}
}

/** Instructions between deadline checks (limits.rs `TICK_INTERVAL`). */
const TICK_INTERVAL = 1000000n;

/** Starts a call into `state`'s component: refuels it and sets its deadline. */
function arm(state) {
	if (state.fuel !== null) {
		for (const g of state.fuelGlobals) g.value = state.fuel;
	}
	state.timedOut = false;
	state.deadline = state.timeout === null ? null : performance.now() + state.timeout;
	for (const t of state.ticks) t.value = TICK_INTERVAL;
}

/** Marks `e` as caused by running out of time or fuel, if that's why `state`'s component stopped. */
function markFuel(state, e) {
	if (!e || typeof e !== "object") return;
	try {
		if (state.timedOut) e.crosscomponentTimeout = true;
		else if (state.fuelGlobals.some((g) => g.value < 0n)) e.crosscomponentOutOfFuel = true;
	} catch {}
}

function stream(mode, sink, log) {
	switch (mode) {
		case "inherit": {
			const decoder = new TextDecoder();
			let pending = "";
			const flush = () => {
				pending += decoder.decode();
				if (pending) log(pending);
				pending = "";
			};
			return {
				write(bytes) {
					pending += decoder.decode(bytes, { stream: true });
					const lines = pending.split("\n");
					pending = lines.pop();
					for (const line of lines) log(line);
				},
				flush,
				blockingFlush: flush,
				drop: flush,
			};
		}
		case "capture":
			return { write: (bytes) => sink(bytes.slice()), blockingFlush() {} };
		default:
			return { write() {}, blockingFlush() {} };
	}
}

/**
 * Sandboxed WASI imports for one component: its own args, env and stdio, no preopened
 * directories, and outgoing HTTP denied. The keys are the unversioned interface names
 * that jco's generated code looks up.
 */
export function wasiImports(shim, args, env, stdoutMode, stdoutSink, stderrMode, stderrSink, state, blocking) {
	quietBlock(shim);
	const cli = shim.cli.createCli({
		arguments: args,
		environment: Object.fromEntries(env),
		stdout: stream(stdoutMode, stdoutSink, (l) => console.log(l)),
		stderr: stream(stderrMode, stderrSink, (l) => console.error(l)),
	});
	const filesystem = { types: shim.filesystem.types, preopens: { getDirectories: () => [] } };
	const http = shim.http && {
		...shim.http,
		outgoingHandler: {
			handle() {
				throw "access-denied";
			},
		},
	};
	const obj = {
		"wasi:cli/environment": cli.environment,
		"wasi:cli/exit": cli.exit,
		"wasi:cli/stderr": cli.stderr,
		"wasi:cli/stdin": cli.stdin,
		"wasi:cli/stdout": cli.stdout,
		"wasi:cli/terminal-input": cli.terminalInput,
		"wasi:cli/terminal-output": cli.terminalOutput,
		"wasi:cli/terminal-stderr": cli.terminalStderr,
		"wasi:cli/terminal-stdin": cli.terminalStdin,
		"wasi:cli/terminal-stdout": cli.terminalStdout,
		"wasi:sockets/instance-network": shim.sockets.instanceNetwork,
		"wasi:sockets/ip-name-lookup": shim.sockets.ipNameLookup,
		"wasi:sockets/network": shim.sockets.network,
		"wasi:sockets/tcp": shim.sockets.tcp,
		"wasi:sockets/tcp-create-socket": shim.sockets.tcpCreateSocket,
		"wasi:sockets/udp": shim.sockets.udp,
		"wasi:sockets/udp-create-socket": shim.sockets.udpCreateSocket,
		"wasi:filesystem/preopens": filesystem.preopens,
		"wasi:filesystem/types": filesystem.types,
		"wasi:io/error": shim.io.error,
		"wasi:io/poll": shim.io.poll,
		"wasi:io/streams": shim.io.streams,
		"wasi:random/random": shim.random.random,
		"wasi:random/insecure": shim.random.insecure,
		"wasi:random/insecure-seed": shim.random.insecureSeed,
		"wasi:clocks/monotonic-clock": blocking ? blockingClock(shim.clocks.monotonicClock, state) : shim.clocks.monotonicClock,
		"wasi:clocks/wall-clock": shim.clocks.wallClock,
		"wasi:http/types": http?.types,
		"wasi:http/incoming-handler": http?.incomingHandler,
		"wasi:http/outgoing-handler": http?.outgoingHandler,
	};
	// Fresh namespace objects, so one component can't modify another's imports.
	for (const [name, ns] of Object.entries(obj)) {
		if (ns !== undefined) obj[name] = Object.create(null, Object.getOwnPropertyDescriptors(ns));
	}
	return obj;
}

/** On a pollable: the state of the component whose sleeps really wait (`blocking_sleeps`). */
const BLOCKING = Symbol("crosscomponent.blocking");

/**
 * `blocking_sleeps`: the monotonic clock of component `state`, whose pollables are tagged so
 * `block` really waits for them (the component's `block` and `poll` imports suspend, JSPI).
 * As natively, a sleep that would end past the call's deadline ends the call at once.
 */
function blockingClock(clock, state) {
	const tagged = (ns, make) => {
		if (state.deadline !== null && performance.now() + Number(ns) / 1e6 > state.deadline) {
			state.timedOut = true;
			state.poisoned = true;
			const err = new Error(`${state.name} would sleep past its deadline`);
			err.crosscomponentTimeout = true;
			throw err;
		}
		const p = make();
		p[BLOCKING] = state;
		return p;
	};
	return {
		...clock,
		subscribeDuration: (d) => tagged(d, () => clock.subscribeDuration(d)),
		subscribeInstant(when) {
			const now = clock.now();
			return tagged(when > now ? when - now : 0n, () => clock.subscribeInstant(when));
		},
	};
}

/**
 * Bindings here are synchronous, so a guest's `pollable.block()` can't wait: the shim's
 * promise from it is ignored, and its race with the pollable's disposal later rejects
 * unhandled ("pollable has been disposed"). Since nothing can await it, `block` only checks
 * the pollable (as the shim does) and creates no promise to wait on. Once per shim.
 */
function quietBlock(shim) {
	const proto = shim.io?.poll?.Pollable?.prototype;
	if (!proto || proto.block?.crosscomponentSync) return;
	const wait = proto.block;
	proto.block = function () {
		// A sleep of a component with `blocking_sleeps`, which awaits this (JSPI).
		const state = this[BLOCKING];
		if (state) return raceDeadline(state, wait.call(this));
		this.ready(); // throws if the pollable was disposed
		return Promise.resolve();
	};
	proto.block.crosscomponentSync = true;
}

/** A JS function that passes its arguments to `f` as one array. */
export function variadic(f) {
	return (...args) => f(args);
}

// ---- Linking components, resources included ----
//
// Each component has a `state`: { name, busy, fuel, fuelGlobals, wrappers, owned }.
// A consumer never sees a provider's objects directly: interfaces are linked through
// `linkInterface`, which guards and refuels every call into the provider and translates
// values both ways. A resource object `R` (an instance of the class exported by its owner)
// reaches any other component as a wrapper `W`, an instance of that component's link class
// for R's class; `REAL` maps wrappers back. Wrappers keep jco's per-component handle tables
// apart, and let a component's resources be dropped when it is unloaded.

const symbolDispose = Symbol.dispose || Symbol.for("dispose");
/** Wrapper -> the resource object it stands for. */
const REAL = new WeakMap();
/** Exported resource class -> the state of the component that owns it. */
const CLASS_OWNER = new WeakMap();

export function newState(name, fuel, timeout) {
	return {
		name,
		busy: false,
		fuel,
		fuelGlobals: [],
		timeout,
		deadline: null,
		timedOut: false,
		// Stopped by a timeout while suspended: like a trap, it can only be unloaded.
		poisoned: false,
		ticks: [],
		wrappers: new Map(),
		owned: new Set(),
		prune: 64,
	};
}

/** Records the resource classes `state`'s component exports (keys starting upper-case). */
export function registerClasses(iface, state) {
	for (const [key, value] of Object.entries(iface ?? {})) {
		if (typeof value === "function" && /^[A-Z]/.test(key)) CLASS_OWNER.set(value, state);
	}
}

function isPlainObject(v) {
	const proto = Object.getPrototypeOf(v);
	return proto === Object.prototype || proto === null;
}

/**
 * Expresses `v` for component `target`: wrappers are unwrapped, then resources owned by
 * `target` stay as they are and others are wrapped in `target`'s link class. Wrappers made
 * for results (`track`) are recorded so they can be dropped when `target` is unloaded.
 */
function express(v, target, track) {
	if (v === null || typeof v !== "object") return v;
	const real = REAL.get(v);
	if (real !== undefined) v = real;
	const cls = v.constructor;
	if (typeof cls === "function" && CLASS_OWNER.has(cls)) {
		if (CLASS_OWNER.get(cls) === target) return v;
		const link = target.wrappers.get(cls);
		if (!link) return v; // jco rejects it with a type error
		const w = Object.create(link.prototype);
		REAL.set(w, v);
		if (track) {
			target.owned.add(new WeakRef(w));
			if (target.owned.size > target.prune) {
				for (const r of target.owned) if (r.deref() === undefined) target.owned.delete(r);
				target.prune = target.owned.size * 2 + 64;
			}
		}
		return w;
	}
	if (Array.isArray(v)) return v.map((x) => express(x, target, track));
	if (ArrayBuffer.isView(v)) return v;
	if (isPlainObject(v)) {
		const out = {};
		for (const [k, x] of Object.entries(v)) out[k] = express(x, target, track);
		return out;
	}
	return v;
}

function isThenable(v) {
	return v !== null && (typeof v === "object" || typeof v === "function") && typeof v.then === "function";
}

/**
 * While component `state` waits for promise `p` (an async import: JSPI has suspended it),
 * fails the wait once the call's deadline passes, as a timeout.
 */
export function raceDeadline(state, p) {
	if (state.deadline === null) return p;
	return new Promise((resolve, reject) => {
		const timeUp = () => {
			state.timedOut = true;
			state.poisoned = true;
			const err = new Error(`${state.name} ran out of time`);
			err.crosscomponentTimeout = true;
			reject(err);
		};
		const left = state.deadline - performance.now();
		if (left <= 0) {
			p.then(undefined, () => {});
			return timeUp();
		}
		const timer = setTimeout(timeUp, left);
		p.then(
			(v) => (clearTimeout(timer), resolve(v)),
			(e) => (clearTimeout(timer), reject(e)),
		);
	});
}

/** Whether this engine has JSPI (`WebAssembly.Suspending`). */
export function hasJspi() {
	return typeof WebAssembly.Suspending === "function" && typeof WebAssembly.promising === "function";
}

/** Calls `f` (with `self` as `this`) in provider `p` on behalf of consumer `c`. */
function through(p, c, f, self, args) {
	const a = args.map((x) => express(x, p, false));
	const failed = (e) => {
		if (e && typeof e === "object" && Object.prototype.hasOwnProperty.call(e, "payload")) {
			const err = new Error(e.message);
			err.payload = express(e.payload, c, true);
			throw err;
		}
		throw e;
	};
	let r;
	try {
		r = callGuarded(p, (...xs) => Reflect.apply(f, self, xs), a);
	} catch (e) {
		failed(e);
	}
	// An async provider: the consumer, transpiled to wait for it, is suspended meanwhile.
	if (isThenable(r)) return raceDeadline(c, r.then((v) => express(v, c, true), failed));
	return express(r, c, true);
}

/** Consumer `c`'s stand-in for provider `p`'s resource class `K`. */
function linkClass(K, p, c) {
	const L = function (...args) {
		return through(p, c, (...a) => Reflect.construct(K, a), undefined, args);
	};
	for (const name of Reflect.ownKeys(K.prototype)) {
		const m = K.prototype[name];
		if (name === "constructor" || typeof m !== "function") continue;
		L.prototype[name] = function (...args) {
			return through(p, c, m, REAL.get(this) ?? this, args);
		};
	}
	for (const name of Reflect.ownKeys(K)) {
		const m = K[name];
		if (["length", "name", "prototype"].includes(name) || typeof m !== "function") continue;
		L[name] = (...args) => through(p, c, m, K, args);
	}
	L.prototype[symbolDispose] = function () {
		const real = REAL.get(this);
		if (real && typeof real[symbolDispose] === "function") callGuarded(p, () => real[symbolDispose](), []);
	};
	return L;
}

/** Links provider `p`'s exported interface object `iface` into consumer `c`. */
export function linkInterface(iface, p, c) {
	const out = Object.create(null);
	for (const [key, value] of Object.entries(iface)) {
		if (typeof value !== "function") {
			out[key] = value;
		} else if (CLASS_OWNER.has(value) || c.wrappers.has(value)) {
			let link = c.wrappers.get(value);
			if (!link) {
				link = linkClass(value, p, c);
				c.wrappers.set(value, link);
			}
			out[key] = link;
		} else {
			out[key] = (...args) => through(p, c, value, undefined, args);
		}
	}
	return out;
}

/** Drops the resources `state`'s component still holds from other components. */
export function disposeOwned(state) {
	for (const r of state.owned) {
		const w = r.deref();
		if (w !== undefined && ESCAPED.has(w)) continue;
		try {
			w?.[symbolDispose]();
		} catch {}
	}
	state.owned.clear();
}

/** Calls `f(...args)` while marking `state` busy, with its fuel refilled. */
export function callGuarded(state, f, args) {
	if (state.busy) {
		const err = new Error(`reentrant call into ${state.name}`);
		err.crosscomponentReentrant = state.name;
		throw err;
	}
	if (state.poisoned) throw new Error(`${state.name} was stopped by a timeout and can only be unloaded`);
	state.busy = true;
	arm(state);
	let r;
	try {
		r = f(...args);
	} catch (e) {
		state.busy = false;
		markFuel(state, e);
		throw e;
	}
	if (!isThenable(r)) {
		state.busy = false;
		return r;
	}
	// An async export (JSPI): busy until it settles.
	return Promise.resolve(r).then(
		(v) => {
			state.busy = false;
			return v;
		},
		(e) => {
			state.busy = false;
			markFuel(state, e);
			throw e;
		},
	);
}

/** Describes a thrown value: what kind of error it is and its payload or message. */
export function classifyError(e) {
	if (e && typeof e === "object") {
		if (Object.prototype.hasOwnProperty.call(e, "payload")) return { kind: "component", payload: e.payload };
		if (e.crosscomponentTimeout) return { kind: "timeout" };
		if (e.crosscomponentOutOfFuel) return { kind: "fuel" };
		if (e.crosscomponentHost) return { kind: "host", message: e.message };
		if (e.crosscomponentReentrant) return { kind: "reentrant", message: e.crosscomponentReentrant };
		if (e.exitError) return { kind: "exit", code: e.code };
		if (e instanceof RangeError && /call stack/i.test(e.message)) return { kind: "trap", message: e.message };
	}
	return { kind: "trap", message: e instanceof Error ? `${e.name}: ${e.message}` : String(e) };
}

/** An Error that marks a host function failure; the details are kept on the Rust side. */
export function hostError(message) {
	const err = new Error(message);
	err.crosscomponentHost = true;
	return err;
}

// ---- Resources defined by the host ----
//
// Each host resource type has one prototype per runtime (`hostProto`), shared by every
// component, holding its methods and dispose. An instance carries the host's `rep`. Each
// component gets its own class (`hostClass`) whose `instanceof` checks the type key, so
// instances pass jco's checks in any component. Owned instances are registered with a
// FinalizationRegistry, so the host still hears about handles that are never dropped
// explicitly (e.g. held by a component that was unloaded).

const HOST_KEY = Symbol("crosscomponent.key");
const HOST_REP = Symbol("crosscomponent.rep");
const HOST_DONE = Symbol("crosscomponent.done");
const hostFinalizer = new FinalizationRegistry(({ drop, rep }) => drop(rep));

function release(o) {
	if (o[HOST_DONE]) return false;
	o[HOST_DONE] = true;
	hostFinalizer.unregister(o);
	return true;
}

export function hostProto(drop) {
	const proto = {};
	Object.defineProperty(proto, symbolDispose, {
		value() {
			if (this[HOST_REP] !== undefined && release(this)) drop(this[HOST_REP]);
		},
	});
	Object.defineProperty(proto, HOST_DONE, { value: false, writable: true });
	return proto;
}

/** A component's class for a host resource type. `ctor` is variadic, or undefined. */
export function hostClass(proto, key, ctor) {
	const L = function (...args) {
		if (!ctor) throw new TypeError("this resource has no constructor");
		return ctor(...args);
	};
	L.prototype = proto;
	Object.defineProperty(L, Symbol.hasInstance, { value: (o) => o != null && o[HOST_KEY] === key });
	return L;
}

/** Adds method `name` to a host resource prototype; `f` receives `[this, ...args]`. */
export function addMethod(proto, name, f) {
	if (Object.prototype.hasOwnProperty.call(proto, name)) return;
	Object.defineProperty(proto, name, {
		value(...args) {
			return f([this, ...args]);
		},
	});
}

/** A handle object for the host's resource `rep`. Owned handles get a finalizer. */
export function hostInstance(proto, key, rep, owned, drop) {
	const o = Object.create(proto);
	Object.defineProperty(o, HOST_KEY, { value: key });
	Object.defineProperty(o, HOST_REP, { value: rep });
	Object.defineProperty(o, HOST_DONE, { value: !owned, writable: true });
	if (owned) hostFinalizer.register(o, { drop, rep }, o);
	return o;
}

/**
 * The `rep` of host resource handle `o` of type `key`, or undefined. `take` marks the
 * handle as handed back to the host (an `own` parameter), so it is never dropped for it.
 */
export function hostRep(o, key, take) {
	if (o == null || typeof o !== "object" || o[HOST_KEY] !== key) return undefined;
	if (take) release(o);
	return o[HOST_REP];
}

// ---- Component-defined resources held by the host ----

/** Wrappers whose resource left their component (now held by the host). */
const ESCAPED = new WeakSet();
const GUEST_KEYS = new WeakMap();
/** Keys for component-defined resource types, apart from host types (which count from 0). */
let nextGuestKey = 0x40000000;

/**
 * For a resource object a component gave the host: `{ obj, key }` with the owner's object
 * and the key of its type, or undefined if `v` isn't a component's resource. `escape`: the
 * component gave it away (so unloading it doesn't dispose it), rather than lending it.
 */
export function heldResource(v, escape) {
	if (v === null || typeof v !== "object") return undefined;
	const real = REAL.get(v);
	if (real !== undefined) {
		if (escape) ESCAPED.add(v);
		v = real;
	}
	const cls = v.constructor;
	if (typeof cls !== "function" || !CLASS_OWNER.has(cls)) return undefined;
	if (!GUEST_KEYS.has(cls)) GUEST_KEYS.set(cls, nextGuestKey++);
	return { obj: v, key: GUEST_KEYS.get(cls) };
}

/** A held resource as component `state` should see it (see `express`). */
export function expressFor(obj, state, owned) {
	return express(obj, state, owned);
}

/** Drops a resource the host held, in its owner. */
export function disposeHeld(obj) {
	const owner = CLASS_OWNER.get(obj.constructor);
	try {
		if (owner && typeof obj[symbolDispose] === "function") callGuarded(owner, () => obj[symbolDispose](), []);
	} catch {}
}

/** Calls `f` in component `state`: as a constructor, or with `self` as `this`. */
export function invoke(state, f, self, construct, args) {
	return callGuarded(state, (...a) => (construct ? Reflect.construct(f, a) : Reflect.apply(f, self, a)), args);
}

// ---- Persistent transpile cache (IndexedDB) ----
//
// Records: { source, imports, core: [[name, bytes]...], used } keyed by a string that
// includes the component's SHA-256. Any failure (no IndexedDB, private mode, quota) reads
// as a miss and skips the write: the cache can only make loads faster, never fail them.

const DB_NAME = "crosscomponent";
const STORE = "transpiled";
const MAX_ENTRIES = 64;
let db = null;

function request(r) {
	return new Promise((resolve, reject) => {
		r.onsuccess = () => resolve(r.result);
		r.onerror = () => reject(r.error);
	});
}

function openDb() {
	db ??= new Promise((resolve, reject) => {
		if (typeof indexedDB === "undefined") throw new Error("no IndexedDB");
		const open = indexedDB.open(DB_NAME, 1);
		open.onupgradeneeded = () => open.result.createObjectStore(STORE).createIndex("used", "used");
		open.onsuccess = () => resolve(open.result);
		open.onerror = () => reject(open.error);
		open.onblocked = () => reject(new Error("IndexedDB upgrade blocked"));
	});
	return db;
}

/** The record for `key`, or null. Marks it as recently used. */
export async function cacheGet(key) {
	try {
		const store = (await openDb()).transaction(STORE, "readwrite").objectStore(STORE);
		const record = await request(store.get(key));
		if (!record) return null;
		record.used = Date.now();
		store.put(record, key);
		return record;
	} catch {
		return null;
	}
}

/** Stores a record, evicting the least recently used beyond MAX_ENTRIES. */
export async function cachePut(key, source, imports, core) {
	try {
		const tx = (await openDb()).transaction(STORE, "readwrite");
		const store = tx.objectStore(STORE);
		store.put({ source, imports, core, used: Date.now() }, key);
		let extra = (await request(store.count())) - MAX_ENTRIES;
		if (extra > 0) {
			const cursor = store.index("used").openCursor();
			cursor.onsuccess = () => {
				const c = cursor.result;
				if (c && extra-- > 0) {
					c.delete();
					c.continue();
				}
			};
		}
		await new Promise((resolve, reject) => {
			tx.oncomplete = resolve;
			tx.onerror = tx.onabort = () => reject(tx.error);
		});
	} catch {}
}

// ---- For the JS SDK ----

/**
 * A host function written in JavaScript, as an import of the component whose state is
 * `state`: what it throws (other than a `ComponentError`-style `{ payload }`, which is a
 * result's err) fails the call as a host error. `owned` lists `[index, key]` of the
 * parameters that are owned host handles, and `escaping` the indices of those that can
 * hold owned handles to component-defined resources.
 *
 * The function sees component-defined resources as their owners' objects, as `call_js`
 * returns them, and what it returns is expressed for the component.
 */
export function hostJs(f, owned, escaping, state, caller, isAsync) {
	return function (...args) {
		// Owned host handles passed to the host are the host's now (see `owned_handles`).
		for (const [i, key] of owned) hostRep(args[i], key, true);
		args = args.map((x, i) => canonical(x, escaping.includes(i)));
		// `host_func_js_with_caller`: the calling component's id comes first.
		if (caller !== undefined) args.unshift(caller);
		const failed = (e) => {
			if (e && typeof e === "object" && Object.prototype.hasOwnProperty.call(e, "payload")) throw e;
			throw hostError(e instanceof Error ? e.message : String(e));
		};
		if (isAsync) {
			// The guest is suspended (JSPI) until this settles, or its deadline passes.
			let p;
			try {
				p = Promise.resolve(f.apply(this, args));
			} catch (e) {
				p = Promise.reject(e);
			}
			return raceDeadline(state, p.then((v) => express(v, state, true), failed));
		}
		try {
			return express(f.apply(this, args), state, true);
		} catch (e) {
			failed(e);
		}
	};
}

/** A function taking `[...args]` from one taking its arguments spread. */
export function unspread(f) {
	return (args) => f(...args);
}

/** Arguments from the host, as component `state` should see them (see `express`). */
export function expressArgs(args, state) {
	return Array.from(args, (x) => express(x, state, false));
}

/**
 * A value a component returned to the host, with its wrappers replaced by the owners'
 * objects (marked escaped, so unloading the component doesn't dispose them).
 */
export function canonicalDeep(v) {
	return canonical(v, true);
}

/**
 * `v` with a component's wrappers replaced by the owners' objects. `escape`: the component
 * gave them away (see `ESCAPED`), rather than lending them.
 */
function canonical(v, escape) {
	if (v === null || typeof v !== "object") return v;
	const real = REAL.get(v);
	if (real !== undefined) {
		if (escape) ESCAPED.add(v);
		return real;
	}
	if (Array.isArray(v)) return v.map((x) => canonical(x, escape));
	if (ArrayBuffer.isView(v)) return v;
	if (isPlainObject(v)) {
		const out = {};
		for (const [k, x] of Object.entries(v)) out[k] = canonical(x, escape);
		return out;
	}
	return v;
}
