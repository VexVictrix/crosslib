// Times calls between two components (fixtures bench-consumer -> bench-provider), linked by
// the runtime and, when bench_composed.wasm exists, composed ahead of time into one
// component (calls through jco's fused adapters). Run with `node bench/run.mjs`.

import { Runtime, setWasiShimUrl } from "../index.js";

const SHIM_URL = new URL("../test/vendor/preview2-shim/dist/browser/index.js", import.meta.url).href;
const FIXTURES = new URL("../../fixtures/target/wasm32-wasip2/release/", import.meta.url);
const RUN = "test:fixtures/bench-run";
const CASES = [
	["noop", 0],
	["bytes", 16], ["bytes", 4096], ["bytes", 65536],
	["text", 16], ["text", 4096],
	["vertices", 4096], ["vertices", 65536],
	["names", 4096],
];

async function bytes(name) {
	const r = await fetch(new URL(`${name}.wasm`, FIXTURES));
	return r.ok ? new Uint8Array(await r.arrayBuffer()) : null;
}

// ns per call of `kind` from inside `id`, timing enough calls for ~100 ms.
async function time(rt, id, kind, size) {
	let n = 16;
	for (;;) {
		const t = performance.now();
		await rt.call(id, RUN, "run", [kind, n, size]);
		const ms = performance.now() - t;
		if (ms > 100) return (ms * 1e6) / n;
		n *= ms < 10 ? 8 : 2;
	}
}

export async function runBench() {
	await setWasiShimUrl(SHIM_URL);
	const setups = [];
	const linked = await Runtime.create();
	await linked.load("bench-provider", await bytes("bench_provider"));
	setups.push(["linked", linked, await linked.load("bench-consumer", await bytes("bench_consumer"))]);
	const composed = await bytes("bench_composed");
	if (composed) {
		const rt = await Runtime.create();
		setups.push(["composed", rt, await rt.load("bench-composed", composed)]);
	}
	const lines = [`${"call".padEnd(16)}${setups.map(([n]) => n.padStart(14)).join("")}`];
	for (const [kind, size] of CASES) {
		const cols = [];
		for (const [, rt, id] of setups) cols.push(await time(rt, id, kind, size));
		const fmt = (ns) => (ns >= 1e6 ? `${(ns / 1e6).toFixed(2)} ms` : ns >= 1e3 ? `${(ns / 1e3).toFixed(2)} µs` : `${ns.toFixed(0)} ns`);
		lines.push(`${`${kind} ${size}`.padEnd(16)}${cols.map((c) => fmt(c).padStart(14)).join("")}`);
	}
	return lines.join("\n");
}
