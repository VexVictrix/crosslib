// crosscomponent for JavaScript: load WebAssembly components in the browser and link them
// to each other at runtime. A thin layer over crosscomponent's Rust browser backend
// (dist/, built by wasm-bindgen). See README.md and index.d.ts.

import init, * as raw from "./dist/crosscomponent_js.js";

let ready = null;

/**
 * Loads the SDK's own wasm module. Called for you by `Runtime.create` and `inspect`; call
 * it first to load the module from somewhere else (`wasmUrl`), or with a
 * `WebAssembly.Module` compiled once and posted to each worker.
 */
export function initialize(wasmUrl) {
	ready ??= init(wasmUrl === undefined ? undefined : { module_or_path: wasmUrl });
	return ready;
}

/** Component bytes from a Uint8Array, an ArrayBuffer (or view) or a fetch Response. */
async function bytesOf(source) {
	if (source instanceof Uint8Array) return source;
	if (source instanceof ArrayBuffer) return new Uint8Array(source);
	if (ArrayBuffer.isView(source)) return new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
	if (typeof Response !== "undefined" && source instanceof Response) {
		if (!source.ok) throw new Error(`fetching the component failed: ${source.status}`);
		return new Uint8Array(await source.arrayBuffer());
	}
	throw new TypeError("a component must be a Uint8Array, an ArrayBuffer or a Response");
}

/** A resource type defined by the host: makes its handles and reads their `rep`. */
export class ResourceType {
	#raw;
	constructor(raw) {
		this.#raw = raw;
	}
	/** An owned handle to the host's resource `rep`, to return from a host function. */
	own(rep) {
		return this.#raw.own(rep);
	}
	/** A borrowed handle to the host's resource `rep`, to pass to a component function. */
	borrow(rep) {
		return this.#raw.borrow(rep);
	}
	/** The `rep` of a handle of this type, or undefined. */
	repOf(handle) {
		return this.#raw.repOf(handle);
	}
}

/** Loaded components, the host's functions and resource types, and the links between them. */
export class Runtime {
	#raw;

	/** Use `Runtime.create`. */
	constructor(rawRuntime) {
		if (!(rawRuntime instanceof raw.RawRuntime)) throw new TypeError("use Runtime.create()");
		this.#raw = rawRuntime;
	}

	/** A runtime whose `load` uses `config` (see `Config`). */
	static async create(config = {}) {
		await initialize();
		return new Runtime(new raw.RawRuntime(config));
	}

	/**
	 * Defines function `name` of host interface `iface` (`""` for top-level imports). With
	 * `{ withCaller: true }`, `fn` gets the calling component's id before the arguments.
	 * With `{ async: true }`, `fn` may return a promise, and the component waits for it.
	 */
	hostFunc(iface, name, fn, options = {}) {
		this.#raw.hostFunc(iface, name, fn, Boolean(options.withCaller), Boolean(options.async));
		return this;
	}

	/**
	 * Provides interface `iface` by forwarding each of `funcs` (WIT names, as
	 * `inspect(bytes).functions[iface]` lists them) to `fn(func, args, caller)`, as async host
	 * functions: typically to a component in another runtime or worker.
	 */
	forwardInterface(iface, funcs, fn) {
		for (const func of funcs) {
			this.hostFunc(iface, func, (caller, ...args) => fn(func, args, caller), { async: true, withCaller: true });
		}
		return this;
	}

	/** Defines resource type `name` of host interface `iface`; `drop(rep)` runs when it's dropped. */
	hostResource(iface, name, drop = () => {}) {
		return new ResourceType(this.#raw.hostResource(iface, name, drop));
	}

	/** Loads, links and instantiates a component. Resolves to its id. */
	async load(name, source, config) {
		return this.#raw.load(name, await bytesOf(source), config);
	}

	/** Loads `[{ name, bytes, config? }]` in dependency order. Resolves to their ids, in the order given. */
	async loadAll(items) {
		const prepared = [];
		for (const item of items) prepared.push({ ...item, bytes: await bytesOf(item.bytes) });
		return this.#raw.loadAll(prepared);
	}

	/** Calls `func` of interface `iface` (`""`: top level) exported by component `id`. */
	call(id, iface, func, args = []) {
		return this.#raw.call(id, iface, func, args);
	}

	/** Runs a WASI command (`wasi:cli/run`). */
	run(id) {
		return this.#raw.run(id);
	}

	/** Replaces component `id`, keeping its id; its dependents are loaded again. */
	async reload(id, source) {
		return this.#raw.reload(id, await bytesOf(source));
	}

	unload(id) {
		this.#raw.unload(id);
	}

	unloadWithDependents(id) {
		return this.#raw.unloadWithDependents(id);
	}

	/** Makes the component named `provider` provide `iface` when several export it (`null`: the default). */
	setProvider(iface, provider) {
		this.#raw.setProvider(iface, provider ?? undefined);
	}

	components() {
		return this.#raw.components();
	}

	exports(id) {
		return this.#raw.exports(id);
	}

	dependencies(id) {
		return this.#raw.dependencies(id);
	}

	stdout(id) {
		return this.#raw.stdout(id);
	}

	stderr(id) {
		return this.#raw.stderr(id);
	}
}

/** What a component imports and exports, without loading it. */
export async function inspect(source) {
	await initialize();
	return raw.inspect(await bytesOf(source));
}

/** Where WASI comes from: `@bytecodealliance/preview2-shim` 0.32's `dist/browser/index.js` (absolute URL). */
export async function setWasiShimUrl(url) {
	await initialize();
	raw.setWasiShimUrl(url);
}

/** Share jco's runtime from `url` (`@bytecodealliance/jco-cm-runtime`'s `dist/`), or bundle it (`null`). */
export async function setJcoRuntimeUrl(url) {
	await initialize();
	raw.setJcoRuntimeUrl(url ?? undefined);
}

/** Whether transpiled components are also kept in IndexedDB (on by default). */
export async function setPersistentCache(enabled) {
	await initialize();
	raw.setPersistentCache(enabled);
}
