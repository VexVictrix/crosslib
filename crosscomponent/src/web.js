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
		const instance = await WebAssembly.instantiate(m, imp);
		const fuel = instance.exports["crosscomponent:fuel"];
		if (fuel) state.fuelGlobals.push(fuel);
		return instance;
	};
	try {
		return await module.instantiate(getCoreModule, imports, instantiateCore);
	} catch (e) {
		markFuel(state, e);
		throw e;
	}
}

/** Marks `e` as caused by running out of fuel if one of `state`'s modules has none left. */
function markFuel(state, e) {
	if (e && typeof e === "object" && state.fuelGlobals.some((g) => g.value < 0n)) {
		try {
			e.crosscomponentOutOfFuel = true;
		} catch {}
	}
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
export function wasiImports(shim, args, env, stdoutMode, stdoutSink, stderrMode, stderrSink) {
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
		"wasi:clocks/monotonic-clock": shim.clocks.monotonicClock,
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

/** A JS function that passes its arguments to `f` as one array. */
export function variadic(f) {
	return (...args) => f(args);
}

/**
 * Wraps a provider's interface object so a call that re-enters a busy component fails.
 * `state.busy` is shared with direct calls from Rust (see `callGuarded`).
 */
export function guardInterface(iface, state) {
	const out = Object.create(null);
	for (const [name, f] of Object.entries(iface)) {
		out[name] = typeof f === "function" ? (...args) => callGuarded(state, f, args) : f;
	}
	return out;
}

/** Calls `f(...args)` while marking `state` busy, with its fuel refilled. */
export function callGuarded(state, f, args) {
	if (state.busy) {
		const err = new Error(`reentrant call into ${state.name}`);
		err.crosscomponentReentrant = state.name;
		throw err;
	}
	state.busy = true;
	if (state.fuel !== null) {
		for (const g of state.fuelGlobals) g.value = state.fuel;
	}
	try {
		return f(...args);
	} catch (e) {
		markFuel(state, e);
		throw e;
	} finally {
		state.busy = false;
	}
}

/** Describes a thrown value: what kind of error it is and its payload or message. */
export function classifyError(e) {
	if (e && typeof e === "object") {
		if (Object.prototype.hasOwnProperty.call(e, "payload")) return { kind: "component", payload: e.payload };
		if (e.crosscomponentOutOfFuel) return { kind: "fuel" };
		if (e.crosscomponentHost) return { kind: "host" };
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
