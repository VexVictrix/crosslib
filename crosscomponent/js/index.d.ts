/**
 * crosscomponent for JavaScript: load WebAssembly components in the browser and link them
 * to each other at runtime.
 *
 * Values follow jco's conventions: numbers (`bigint` for 64-bit integers), strings, objects
 * with camelCase fields for records, `{ tag, val }` for variants, strings for enums,
 * objects of booleans for flags, `T | undefined` for options, typed arrays for lists of
 * numbers. A function returning a WIT `result` gives `{ tag: "ok" | "err", val }`.
 */

/** What a component may do. The default grants nothing. */
export interface Config {
	/** `wasi:cli` arguments. */
	args?: string[];
	/** `wasi:cli` environment variables. */
	env?: Record<string, string>;
	stdout?: "discard" | "inherit" | "capture";
	stderr?: "discard" | "inherit" | "capture";
	/** Instructions allowed per call (roughly). `null`: unlimited (default). */
	fuel?: number | bigint | null;
	/** Bytes of linear memory per memory. Default 64 MiB; `null`: unlimited. */
	maxMemory?: number | null;
	/** Milliseconds allowed per call. `null`: unlimited (default). */
	timeout?: number | null;
	/** Patterns of what it may import (`"wasi:cli/*"`, `"game:api/world"`, a top-level function, `"*"`). `null`: anything (default). */
	allowImports?: string[] | null;
	/**
	 * Whether WASI sleeps really wait, the component suspended (JSPI) while the page goes on.
	 * Default `false`: they return at once. A sleep that would end past `timeout`'s deadline
	 * fails the call at once with `"Timeout"`. Makes the component, and those importing from
	 * it, async: slower calls.
	 */
	blockingSleeps?: boolean;
}

/** Thrown by the SDK. `kind` names the failure; some kinds carry more fields. */
export interface CrossComponentError extends Error {
	kind:
		| "Invalid"
		| "UnresolvedImport"
		| "Denied"
		| "Ambiguous"
		| "Cycle"
		| "Unsupported"
		| "NoSuchComponent"
		| "NoSuchExport"
		| "InUse"
		| "Type"
		| "Trap"
		| "OutOfFuel"
		| "Timeout"
		| "Reentrant"
		| "Exit"
		| "Host"
		| "Busy";
	component?: string;
	import?: string;
	interface?: string;
	providers?: string[];
	components?: string[];
	dependents?: number[];
	code?: number;
}

/** Component bytes. */
export type Source = Uint8Array | ArrayBuffer | ArrayBufferView | Response;

/** A handle to a resource defined by the host. */
export type Handle = object;

/** A resource type defined by the host. */
export declare class ResourceType {
	/** An owned handle to the host's resource `rep`, to return from a host function. */
	own(rep: number): Handle;
	/** A borrowed handle to the host's resource `rep`, to pass to a component function. */
	borrow(rep: number): Handle;
	/** The `rep` of a handle of this type, or undefined. */
	repOf(handle: unknown): number | undefined;
}

export interface ComponentInfo {
	imports: string[];
	exports: string[];
	importFuncs: string[];
	exportFuncs: string[];
	/** Imported interfaces WASI doesn't provide. */
	requires: string[];
	/** The functions of each imported or exported interface, by its full name, with WIT names (`"[method]counter.get"`). */
	functions: Record<string, string[]>;
}

/** Options for `Runtime.hostFunc`. */
export interface HostFuncOptions {
	/** Pass the calling component's id before the arguments. */
	withCaller?: boolean;
	/**
	 * `fn` may return a promise, and the component waits for it, suspended (JSPI), while the
	 * page goes on. Components that import it, and those that import from them, are
	 * transpiled for JSPI: slower calls, and a browser with JSPI is needed. The component's
	 * `timeout` covers the wait. What it rejects with traps the component.
	 */
	async?: boolean;
}

/** Loaded components, the host's functions and resource types, and the links between them. */
export declare class Runtime {
	private constructor();
	/** A runtime whose `load` uses `config`. */
	static create(config?: Config): Promise<Runtime>;
	/**
	 * Defines function `name` of host interface `iface` (`""` for functions a world imports at
	 * the top level). Resource functions use their WIT names: `"[constructor]entity"`,
	 * `"[method]entity.move-by"` (the handle comes first), `"[static]entity.spawn"`.
	 * What `fn` throws fails the component's call with a `"Host"` error. Component-defined
	 * resources arrive as their owners' objects (as `call` returns them): owned ones are
	 * yours, and borrowed ones are only valid during the call.
	 *
	 * With `{ withCaller: true }`, `fn` is called with the calling component's id first,
	 * then the arguments.
	 */
	hostFunc(iface: string, name: string, fn: (...args: any[]) => any, options?: HostFuncOptions): this;
	/**
	 * Provides interface `iface` by forwarding each of `funcs` (WIT names, as
	 * `inspect(bytes).functions[iface]` lists them) to `fn(func, args, caller)`, as async host
	 * functions. Values pass through as they are; resources don't cross this way.
	 */
	forwardInterface(iface: string, funcs: string[], fn: (func: string, args: any[], caller: number) => any): this;
	/** Defines resource type `name` of host interface `iface`; `drop(rep)` runs when a component drops its handle. */
	hostResource(iface: string, name: string, drop?: (rep: number) => void): ResourceType;
	/** Loads, links and instantiates a component. Resolves to its id. */
	load(name: string, source: Source, config?: Config): Promise<number>;
	/** Loads a batch in dependency order, rolling back on failure. Resolves to their ids, in the order given. */
	loadAll(items: { name: string; bytes: Source; config?: Config }[]): Promise<number[]>;
	/**
	 * Calls `func` of interface `iface` (`""`: top level) exported by component `id`.
	 * Resources a component returns are its objects, owned by you: pass them back, or
	 * release them with `obj[Symbol.dispose]()`.
	 */
	call(id: number, iface: string, func: string, args?: unknown[]): Promise<any>;
	/** Runs a WASI command (`wasi:cli/run`). */
	run(id: number): Promise<void>;
	/** Replaces component `id`, keeping its id; its dependents are loaded again. On failure nothing changes. */
	reload(id: number, source: Source): Promise<void>;
	/** Unloads `id`; fails with `"InUse"` if components are linked to it. */
	unload(id: number): void;
	/** Unloads `id` and what depends on it. Returns the ids, dependents first. */
	unloadWithDependents(id: number): number[];
	/** Makes the component named `provider` provide `iface` when several export it (`null`: the most recently loaded). */
	setProvider(iface: string, provider: string | null): void;
	components(): number[];
	exports(id: number): string[];
	dependencies(id: number): number[];
	/** Output captured with `stdout: "capture"`. */
	stdout(id: number): string;
	stderr(id: number): string;
}

/**
 * Loads the SDK's own wasm module (done for you). Call it first to load the module from
 * `wasmUrl`, or to pass a `WebAssembly.Module` compiled once and posted to each worker.
 */
export declare function initialize(wasmUrl?: string | URL | WebAssembly.Module): Promise<unknown>;
/** What a component imports and exports, without loading it. */
export declare function inspect(source: Source): Promise<ComponentInfo>;
/** Where WASI comes from: `@bytecodealliance/preview2-shim` 0.32's `dist/browser/index.js` (absolute URL). */
export declare function setWasiShimUrl(url: string): Promise<void>;
/** Share jco's runtime from `url` (`@bytecodealliance/jco-cm-runtime`'s `dist/`), or bundle it (`null`). */
export declare function setJcoRuntimeUrl(url: string | null): Promise<void>;
/** Whether transpiled components are also kept in IndexedDB (on by default). */
export declare function setPersistentCache(enabled: boolean): Promise<void>;
