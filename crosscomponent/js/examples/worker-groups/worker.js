// The worker side of the worker-groups recipe (see README.md): one crosscomponent Runtime per
// worker. The page (groups.js) sends it operations; it asks the page for every function of an
// interface the page `provide`s, which is how host functions and links to other groups work.
//
// Messages from the page: { op, seq, ... } with op one of init, provide, load, call, unload,
// and { op: "reply", seq, value | error } answering a "forward". Messages to the page:
// { op: "done", seq, value | error } and { op: "forward", seq, iface, func, args, caller }.

let sdk;
let rt;
/** Forwards waiting for the page's reply: seq -> { resolve, reject }. */
const waiting = new Map();
let nextForward = 0;

/** An error as plain data: structured clone keeps neither `kind` nor the class. */
const plain = (e) => ({ kind: e?.kind ?? "Error", message: e?.message ?? String(e) });
const revive = (e) => Object.assign(new Error(e.message), e);

async function handle(m) {
	switch (m.op) {
		case "init":
			sdk = await import(m.sdkUrl);
			await sdk.initialize(m.module);
			if (m.shimUrl) await sdk.setWasiShimUrl(m.shimUrl);
			rt = await sdk.Runtime.create(m.config ?? {});
			return undefined;
		case "provide":
			// Every function of the interface asks the page, and the guest waits (JSPI).
			rt.forwardInterface(m.iface, m.funcs, (func, args, caller) => {
				const seq = nextForward++;
				return new Promise((resolve, reject) => {
					waiting.set(seq, { resolve, reject });
					postMessage({ op: "forward", seq, iface: m.iface, func, args, caller });
				});
			});
			return undefined;
		case "load":
			return rt.load(m.name, m.bytes, m.config);
		case "call":
			// While a call waits on the page, more calls can come in (a chain back into this
			// group): the SDK lets them through, reentrancy-checked.
			return rt.call(m.id, m.iface, m.func, m.args);
		case "unload":
			return rt.unload(m.id);
		default:
			throw new Error(`unknown operation ${m.op}`);
	}
}

self.onmessage = async ({ data: m }) => {
	if (m.op === "reply") {
		const w = waiting.get(m.seq);
		waiting.delete(m.seq);
		if (m.error) w?.reject(revive(m.error));
		else w?.resolve(m.value);
		return;
	}
	try {
		postMessage({ op: "done", seq: m.seq, value: await handle(m) });
	} catch (e) {
		postMessage({ op: "done", seq: m.seq, error: plain(e) });
	}
};
