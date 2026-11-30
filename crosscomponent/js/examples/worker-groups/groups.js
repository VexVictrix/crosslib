// The page side of the worker-groups recipe (see README.md): a Group is a crosscomponent
// Runtime in its own worker. The page is the hub: it answers the interfaces a group was
// `provide`d (host functions, or calls into other groups), and it is the watchdog: a call
// that outlives the group's `watchdog` terminates the worker.

const SDK_URL = new URL("../../index.js", import.meta.url).href;
const SDK_WASM = new URL("../../dist/crosscomponent_js_bg.wasm", import.meta.url);

let compiled = null;
/** The SDK's wasm module, compiled once and posted to every worker. */
export function sdkModule() {
	compiled ??= WebAssembly.compileStreaming(fetch(SDK_WASM));
	return compiled;
}

const failure = (kind, message) => Object.assign(new Error(message), { kind });
const revive = (e) => Object.assign(new Error(e.message), e);
const plain = (e) => ({ kind: e?.kind ?? "Error", message: e?.message ?? String(e) });

export class Group {
	/** Whether the worker was terminated (by the watchdog or `terminate`): calls fail until `restart`. */
	dead = false;
	#options;
	#worker = null;
	#seq = 0;
	/** seq -> { resolve, reject, timer } */
	#pending = new Map();
	/** iface -> fn(func, args, caller), answering the group's forwards. */
	#providers = new Map();
	/** provide and load operations, replayed by `restart` (ids come out the same). */
	#setup = [];

	/**
	 * A group named `name`. Options: `watchdog` (ms a call may take before the worker is
	 * terminated; the components' own `Config.timeout` should be shorter), `config` (the
	 * runtime's `Config`), `shimUrl` (absolute URL of the WASI shim), `sdkUrl` (the SDK's
	 * `index.js`), `module` (the SDK's compiled wasm; `sdkModule()` by default).
	 */
	static async create(name, options = {}) {
		const g = new Group(name, options);
		await g.#start();
		return g;
	}

	constructor(name, options) {
		this.name = name;
		this.#options = options;
	}

	async #start() {
		this.#worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module", name: this.name });
		this.#worker.onmessage = ({ data }) => this.#receive(data);
		this.dead = false;
		const { config, shimUrl, sdkUrl = SDK_URL } = this.#options;
		const module = this.#options.module ?? (await sdkModule());
		await this.#send({ op: "init", sdkUrl, module, shimUrl, config });
	}

	#send(message, watchdog = null) {
		if (this.dead) return Promise.reject(failure("Trap", `group ${this.name} was terminated; restart it`));
		const seq = this.#seq++;
		return new Promise((resolve, reject) => {
			const timer =
				watchdog === null ? null : setTimeout(() => this.#kill(failure("Timeout", `group ${this.name} ran out of time`)), watchdog);
			this.#pending.set(seq, { resolve, reject, timer });
			this.#worker.postMessage({ ...message, seq });
		});
	}

	#receive(m) {
		if (m.op === "done") {
			const p = this.#pending.get(m.seq);
			if (!p) return;
			this.#pending.delete(m.seq);
			clearTimeout(p.timer);
			if (m.error) p.reject(revive(m.error));
			else p.resolve(m.value);
		} else if (m.op === "forward") {
			const answer = (reply) => this.#worker?.postMessage({ op: "reply", seq: m.seq, ...reply });
			const fn = this.#providers.get(m.iface);
			Promise.resolve()
				.then(() => fn(m.func, m.args, m.caller))
				.then(
					(value) => answer({ value }),
					(e) => answer({ error: plain(e) }),
				);
		}
	}

	/** Terminates the worker and fails what is waiting on it with `error`. */
	#kill(error) {
		if (this.dead) return;
		this.dead = true;
		this.#worker.terminate();
		this.#worker = null;
		for (const p of this.#pending.values()) {
			clearTimeout(p.timer);
			p.reject(error);
		}
		this.#pending.clear();
	}

	/**
	 * Provides interface `iface` to the group's components: each of `funcs` (from
	 * `inspect(bytes).functions`) calls `fn(func, args, caller)` on the page. `fn` may return a
	 * promise, for example another group's `call`, which is how groups link to each other.
	 */
	async provide(iface, funcs, fn) {
		this.#providers.set(iface, fn);
		const op = { op: "provide", iface, funcs };
		await this.#send(op);
		this.#setup.push(op);
	}

	/** Loads a component into the group. Resolves to its id. */
	async load(name, bytes, config) {
		const op = { op: "load", name, bytes, config };
		const id = await this.#send(op);
		this.#setup.push(op);
		return id;
	}

	/** Calls a component of the group, terminating the worker if the call outlives the watchdog. */
	call(id, iface, func, args = []) {
		return this.#send({ op: "call", id, iface, func, args }, this.#options.watchdog ?? null);
	}

	/** Terminates the worker. Calls fail with `"Trap"` until `restart`. */
	terminate() {
		this.#kill(failure("Trap", `group ${this.name} was terminated`));
	}

	/** A new worker with the same interfaces and components (same ids), their state starting over. */
	async restart() {
		if (!this.dead) this.terminate();
		await this.#start();
		for (const op of this.#setup) await this.#send(op);
	}
}
