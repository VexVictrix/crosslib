// Browser tests of the SDK's public API (../index.js), on the fixtures in ../../fixtures.
// Run with `node test/run.mjs` after ./build.sh.

import { Runtime, inspect, setWasiShimUrl } from "../index.js";
import { Group } from "../examples/worker-groups/groups.js";

const SHIM_URL = new URL("./vendor/preview2-shim/dist/browser/index.js", import.meta.url).href;

const FIXTURES = new URL("../../fixtures/target/wasm32-wasip2/release/", import.meta.url);
const cache = new Map();
async function wasm(name) {
	if (!cache.has(name)) cache.set(name, new Uint8Array(await (await fetch(new URL(`${name}.wasm`, FIXTURES))).arrayBuffer()));
	return cache.get(name);
}

function same(a, b) {
	if (a === b) return true;
	if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
	const ka = Object.keys(a);
	return ka.length === Object.keys(b).length && ka.every((k) => same(a[k], b[k]));
}
function eq(actual, expected, what) {
	if (!same(actual, expected)) throw new Error(`${what}: expected ${show(expected)}, got ${show(actual)}`);
}
const show = (v) => JSON.stringify(v, (_, x) => (typeof x === "bigint" ? `${x}n` : x));
async function rejects(promise, kind, what) {
	try {
		await promise;
	} catch (e) {
		if (e?.kind === kind) return e;
		throw new Error(`${what}: expected a ${kind} error, got ${e?.kind}: ${e?.message ?? e}`);
	}
	throw new Error(`${what}: expected a ${kind} error`);
}

const MATH = "test:fixtures/math";
const symbolDispose = Symbol.dispose || Symbol.for("dispose");

const tests = {
	async "values and host functions"() {
		const rt = await Runtime.create();
		const logged = [];
		rt.hostFunc("test:fixtures/log", "log", (msg) => void logged.push(msg));
		const p = await rt.load("provider", await wasm("provider"));
		eq(await rt.call(p, MATH, "add", [1, 2]), 3, "add");
		eq(await rt.call(p, MATH, "greet", ["js"]), "hello, js!", "greet");
		eq(logged, ["greeting js"], "log");
		eq(await rt.call(p, MATH, "translate", [{ x: 1, y: 5 }, 10]), { x: 11, y: 5 }, "translate");
		eq(await rt.call(p, MATH, "area", [{ tag: "circle", val: 2 }]), { tag: "ok", val: 12n }, "area");
		eq(await rt.call(p, MATH, "area", [{ tag: "empty" }]), { tag: "err", val: "empty shape" }, "area empty");
		eq(rt.exports(p), ["test:fixtures/math@0.1.0"], "exports");
	},

	async "host functions told their caller"() {
		const rt = await Runtime.create();
		const seen = [];
		rt.hostFunc("test:fixtures/log", "log", (caller, msg) => void seen.push([caller, msg]), { withCaller: true });
		const a = await rt.load("provider", await wasm("provider"));
		const b = await rt.load("provider", await wasm("provider"));
		await rt.call(b, MATH, "greet", ["b"]);
		await rt.call(a, MATH, "greet", ["a"]);
		eq(seen, [[b, "greeting b"], [a, "greeting a"]], "callers");
	},

	async "async host functions"() {
		const rt = await Runtime.create();
		const events = [];
		const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
		rt.hostFunc(
			"test:fixtures/log",
			"log",
			async (msg) => {
				events.push(`start ${msg}`);
				await sleep(30);
				events.push(`end ${msg}`);
			},
			{ async: true },
		);
		const p = await rt.load("provider", await wasm("provider"));
		// The page goes on while the guest waits.
		const ticking = sleep(5).then(() => events.push("tick"));
		eq(await rt.call(p, MATH, "greet", ["js"]), "hello, js!", "greet");
		await ticking;
		eq(events, ["start greeting js", "tick", "end greeting js"], "events");
		const c = await rt.load("consumer", await wasm("consumer"));
		eq(await rt.call(c, "test:fixtures/app", "run"), '42 hello, consumer! (6, 3) Ok(18) Err("empty shape")', "consumer");

		const slow = await Runtime.create({ timeout: 50 });
		slow.hostFunc("test:fixtures/log", "log", () => new Promise(() => {}), { async: true });
		const q = await slow.load("provider", await wasm("provider"));
		await rejects(slow.call(q, MATH, "greet", ["x"]), "Timeout", "never settles");
		await rejects(slow.call(q, MATH, "add", [1, 2]), "Trap", "after the timeout");
	},

	async "calls from async host functions"() {
		const rt = await Runtime.create();
		let other, self;
		const seen = [];
		rt.hostFunc(
			"test:fixtures/log",
			"log",
			async (caller) => {
				if (caller !== self) return;
				seen.push(await rt.call(other, MATH, "add", [20, 22]));
				try {
					await rt.call(self, MATH, "add", [1, 2]);
					seen.push("no error");
				} catch (e) {
					seen.push(e.kind);
				}
			},
			{ async: true, withCaller: true },
		);
		self = await rt.load("provider", await wasm("provider"));
		other = await rt.load("provider", await wasm("provider"));
		eq(await rt.call(self, MATH, "greet", ["js"]), "hello, js!", "greet");
		eq(seen, [42, "Reentrant"], "nested calls");
	},

	async "blocking sleeps"() {
		const rt = await Runtime.create({ blockingSleeps: true, args: ["sleeper", "40"] });
		const s = await rt.load("sleeper", await wasm("sleeper"));
		let ticked = false;
		setTimeout(() => (ticked = true), 5);
		const t0 = performance.now();
		eq(await rt.call(s, "test:fixtures/app", "run"), "woke", "run");
		if (performance.now() - t0 < 35) throw new Error("the sleep didn't wait");
		eq(ticked, true, "the page ran during the sleep");

		const quick = await Runtime.create({ blockingSleeps: true, timeout: 100 });
		const q = await quick.load("sleeper", await wasm("sleeper"));
		await rejects(quick.call(q, "test:fixtures/app", "run"), "Timeout", "a 30 s sleep");
	},

	async "linking, batches and reload"() {
		const rt = await Runtime.create();
		rt.hostFunc("test:fixtures/log", "log", () => {});
		const [c, p] = await rt.loadAll([
			{ name: "consumer", bytes: await wasm("consumer") },
			{ name: "provider", bytes: await wasm("provider") },
		]);
		eq(rt.dependencies(c), [p], "dependencies");
		const expected = '42 hello, consumer! (6, 3) Ok(18) Err("empty shape")';
		eq(await rt.call(c, "test:fixtures/app", "run"), expected, "run");
		await rt.reload(p, await wasm("provider"));
		eq(rt.components(), [p, c], "same ids after reload");
		eq(await rt.call(c, "test:fixtures/app", "run"), expected, "run after reload");
		eq(rt.unloadWithDependents(p), [c, p], "unload");
	},

	async "errors"() {
		const rt = await Runtime.create({ stdout: "capture" });
		rt.hostFunc("test:fixtures/log", "log", () => {
			throw new Error("no logging");
		});
		await rejects(rt.load("consumer", await wasm("consumer")), "UnresolvedImport", "consumer alone");
		const p = await rt.load("provider", await wasm("provider"));
		const e = await rejects(rt.call(p, MATH, "greet", ["x"]), "Host", "host error");
		eq(e.message, "host function failed: no logging", "host error message");
		await rejects(rt.call(p, MATH, "add", ["x", 1]), "Type", "wrong argument");
		await rejects(rt.call(p, MATH, "nope"), "NoSuchExport", "missing export");
		const denied = await rejects(rt.load("provider", await wasm("provider"), { allowImports: [] }), "Denied", "denied");
		eq([denied.component, denied.import], ["provider", "test:fixtures/log@0.1.0"], "denied import");
		const spin = await wasm("spin");
		await rejects(rt.call(await rt.load("spin", spin, { timeout: 200 }), "test:fixtures/app", "run"), "Timeout", "timeout");
		await rejects(rt.call(await rt.load("spin", spin, { fuel: 1_000_000 }), "test:fixtures/app", "run"), "OutOfFuel", "fuel");
		// Synchronous methods can't wait for a running operation.
		const pending = rt.call(p, MATH, "add", [1, 1]);
		try {
			rt.components();
		} catch (err) {
			eq(err.kind, "Busy", "busy");
		}
		await pending;
	},

	async "host resources"() {
		const rt = await Runtime.create();
		const G = "test:fixtures/game";
		const world = new Map();
		let next = 0;
		let badDrops = 0;
		const entity = rt.hostResource(G, "entity", (rep) => {
			if (!world.delete(rep)) badDrops++;
		});
		const spawn = (name, x) => {
			world.set(++next, { name, x });
			return entity.own(next);
		};
		const of = (handle) => world.get(entity.repOf(handle));
		rt.hostFunc(G, "[constructor]entity", (name) => spawn(name, 0));
		rt.hostFunc(G, "[static]entity.spawn", (x) => spawn(`spawned${x}`, x));
		rt.hostFunc(G, "[method]entity.name", (self) => of(self).name);
		rt.hostFunc(G, "[method]entity.move-by", (self, dx) => (of(self).x += dx));
		rt.hostFunc(G, "despawn", (e) => void world.delete(entity.repOf(e)));
		rt.hostFunc(G, "count", () => world.size);
		const m = await rt.load("host-mod", await wasm("host_mod"));
		eq(await rt.call(m, "test:fixtures/app", "run"), "a x=5 y=7 counts=2,1,0", "run");
		eq(world.size, 0, "entities left");
		const handle = await rt.call(m, "test:fixtures/keeper", "handoff");
		eq(entity.repOf(handle) !== undefined && world.size === 1, true, "handoff");
		eq(await rt.call(m, "test:fixtures/keeper", "inspect", [handle]), "handed at 0", "lend it back");
		// Handles given to the host aren't dropped again when garbage-collected.
		if (globalThis.gc) {
			for (let i = 0; i < 5; i++) {
				globalThis.gc();
				await new Promise((r) => setTimeout(r, 10));
			}
		}
		eq(badDrops, 0, "drops of entities that don't exist");
	},

	async "component resources"() {
		const rt = await Runtime.create();
		const C = "test:fixtures/counters";
		const p = await rt.load("counter-provider", await wasm("counter_provider"));
		const live = () => rt.call(p, C, "live");
		const c = await rt.call(p, C, "[constructor]counter", [5]);
		eq(await rt.call(p, C, "[method]counter.increment", [c]), 6, "increment");
		const [list, extra] = await rt.call(p, C, "split", [c]);
		eq([await rt.call(p, C, "[method]counter.get", [list[1]]), await rt.call(p, C, "[method]counter.get", [extra])], [12, 18], "split");
		eq(await live(), 4, "live after split");
		for (const r of [...list, extra]) r[symbolDispose]();
		eq(await live(), 1, "after disposing");
		eq(await rt.call(p, C, "consume", [c]), 6, "consume");
		eq(await live(), 0, "after consume");
	},

	async "component resources in host functions"() {
		const rt = await Runtime.create();
		const C = "test:fixtures/counters";
		const R = "test:fixtures/registry";
		const held = [];
		let peeked;
		rt.hostFunc(R, "deposit", (c) => held.push(c))
			.hostFunc(R, "withdraw", () => held.pop())
			.hostFunc(R, "peek", (c) => ((peeked = c), true));
		const p = await rt.load("counter-provider", await wasm("counter_provider"));
		const u = await rt.load("registry-user", await wasm("registry_user"));
		eq(await rt.call(u, "test:fixtures/app", "run"), "held=1,2 seen=true back=Some(10)", "run");
		eq(await rt.call(p, C, "live"), 1, "the host's counter is left");
		eq(typeof peeked, "object", "peeked");
		// The host's counter outlives the component that gave it.
		rt.unload(u);
		eq(await rt.call(p, C, "live"), 1, "after unloading the user");
		eq(await rt.call(p, C, "[method]counter.get", [held[0]]), 6, "get");
		eq(await rt.call(p, C, "consume", [held.pop()]), 6, "consume");
		eq(await rt.call(p, C, "live"), 0, "after consume");
	},

	async "top-level functions and WASI"() {
		const rt = await Runtime.create({ args: ["hello", "a", "b"], env: { GREETING: "hi" }, stdout: "capture", stderr: "capture" });
		const h = await rt.load("hello", await wasm("hello"));
		await rt.run(h);
		eq(rt.stdout(h), "hello from wasi: a b\n", "stdout");
		eq(rt.stderr(h), "GREETING=hi\n", "stderr");
		rt.hostFunc("", "scale", (x) => x * 10).hostFunc("", "log-line", () => {});
		const t = await rt.load("toplevel", await wasm("toplevel"));
		eq(await rt.call(t, "", "run", [4]), "40", "top-level run");
	},

	async "forwarding an interface"() {
		const funcs = (await inspect(await wasm("provider"))).functions["test:fixtures/math@0.1.0"];
		const there = await Runtime.create();
		there.hostFunc("test:fixtures/log", "log", () => {});
		const p = await there.load("provider", await wasm("provider"));
		const here = await Runtime.create();
		here.forwardInterface("test:fixtures/math", funcs, (func, args) => there.call(p, MATH, func, args));
		const c = await here.load("consumer", await wasm("consumer"));
		eq(await here.call(c, "test:fixtures/app", "run"), '42 hello, consumer! (6, 3) Ok(18) Err("empty shape")', "run");
	},

	async "worker groups (examples/worker-groups)"() {
		const logs = [];
		const funcs = (await inspect(await wasm("provider"))).functions["test:fixtures/math@0.1.0"];
		// Group b: a provider, whose log calls back into group a.
		const a = await Group.create("a", { shimUrl: SHIM_URL });
		const b = await Group.create("b", { shimUrl: SHIM_URL });
		let a2;
		await b.provide("test:fixtures/log", ["log"], async (func, [msg]) => {
			logs.push(msg);
			logs.push(await a.call(a2, MATH, "add", [1, 2]));
		});
		const p = await b.load("provider", await wasm("provider"));
		// Group a: its own provider (a2), and a consumer linked to b's provider.
		await a.provide("test:fixtures/log", ["log"], () => {});
		a2 = await a.load("provider", await wasm("provider"));
		await a.provide("test:fixtures/math", funcs, (func, args) => b.call(p, MATH, func, args));
		const c = await a.load("consumer", await wasm("consumer"));
		// c (a) -> p (b) -> log (page) -> a2 (a, while c waits).
		eq(await a.call(c, "test:fixtures/app", "run"), '42 hello, consumer! (6, 3) Ok(18) Err("empty shape")', "run");
		eq(logs, ["greeting consumer", 3], "logs");

		// The watchdog: `spin` loops with no fuel or timeout, so only terminating stops it.
		const s = await Group.create("s", { shimUrl: SHIM_URL, watchdog: 300 });
		await s.provide("test:fixtures/log", ["log"], () => {});
		const sp = await s.load("provider", await wasm("provider"));
		const spin = await s.load("spin", await wasm("spin"));
		await rejects(s.call(spin, "test:fixtures/app", "run"), "Timeout", "spin");
		eq(s.dead, true, "terminated");
		await rejects(s.call(sp, MATH, "add", [1, 2]), "Trap", "after termination");
		await s.restart();
		eq(await s.call(sp, MATH, "add", [1, 2]), 3, "after restart");
		for (const g of [a, b, s]) g.terminate();
	},

	async "inspect"() {
		const info = await inspect(await wasm("provider"));
		eq(info.requires, ["test:fixtures/log@0.1.0"], "requires");
		eq(info.exports, ["test:fixtures/math@0.1.0"], "exports");
		const top = await inspect(await wasm("toplevel"));
		eq([top.importFuncs, top.exportFuncs], [["log-line", "scale"], ["run"]], "top-level");
	},
};

export async function runTests() {
	await setWasiShimUrl(SHIM_URL);
	const lines = [];
	for (const [name, test] of Object.entries(tests)) {
		try {
			await test();
			lines.push(`ok ${name}`);
		} catch (e) {
			lines.push(`FAIL ${name}: ${e?.kind ? `[${e.kind}] ` : ""}${e?.message ?? e}`);
		}
	}
	return lines.join("\n");
}
