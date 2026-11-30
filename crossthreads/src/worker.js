// crossthreads' Web Worker shim. Imported by the wasm-bindgen glue on every thread, and also
// the entry script of each worker: pool workers (threaded builds, shared memory) and isolates
// (both builds: one module instance and memory per worker, bytes in and out).

// Keep every worker referenced: Firefox may otherwise collect a worker that shares memory
// with this thread but has no `Worker` object pointing at it.
const workers = [];

export function startWorker(module, memory, glueUrl) {
	const worker = new Worker(new URL(import.meta.url), { type: 'module', name: 'crossthreads' });
	worker.addEventListener('error', (event) => console.error('crossthreads: worker failed', event));
	// A worker's own URL is its script's, so pass the page URL on for resolving relative URLs.
	const baseURI = globalThis.document?.baseURI ?? globalThis.crossthreadsBaseURI ?? location.href;
	worker.postMessage({ crossthreads: { module, memory, glueUrl, baseURI } });
	workers.push(worker);
}

if (typeof WorkerGlobalScope !== 'undefined' && self instanceof WorkerGlobalScope && self.name === 'crossthreads') {
	self.addEventListener('message', async ({ data }) => {
		const init = data?.crossthreads;
		if (!init) return;
		globalThis.crossthreadsBaseURI = init.baseURI;
		const glue = await import(init.glueUrl);
		await glue.default({ module_or_path: init.module, memory: init.memory });
		glue.__crossthreads_worker();
	}, { once: true });
}

// ---- Isolates ---------------------------------------------------------------------------

const isolates = { idle: [], count: 0, queue: [] };

// Runs one job on an idle isolate, starting up to hardwareConcurrency of them on demand.
export function isolateRun(module, glueUrl, trampoline, f, input) {
	return new Promise((resolve, reject) => {
		isolates.queue.push({ module, glueUrl, trampoline, f, input, resolve, reject });
		pumpIsolates();
	});
}

function pumpIsolates() {
	while (isolates.queue.length) {
		let worker = isolates.idle.pop();
		if (!worker) {
			if (isolates.count >= hardwareConcurrency()) return;
			worker = startIsolate(isolates.queue[0].module, isolates.queue[0].glueUrl);
		}
		const job = isolates.queue.shift();
		worker.job = job;
		worker.postMessage({ run: { trampoline: job.trampoline, f: job.f, input: job.input } }, [job.input.buffer]);
	}
}

function startIsolate(module, glueUrl) {
	const worker = new Worker(new URL(import.meta.url), { type: 'module', name: 'crossthreads-isolate' });
	isolates.count++;
	const finish = (error, output) => {
		const job = worker.job;
		worker.job = null;
		if (error === undefined) {
			isolates.idle.push(worker);
			job.resolve(output);
		} else {
			// A trapped instance can't be reused: replace the worker.
			worker.terminate();
			isolates.count--;
			job?.reject(new Error(error));
		}
		pumpIsolates();
	};
	worker.onmessage = ({ data }) => finish(data.error, data.output);
	worker.onerror = (event) => {
		event.preventDefault();
		finish(event.message || 'isolate worker failed');
	};
	const baseURI = globalThis.document?.baseURI ?? globalThis.crossthreadsBaseURI ?? location.href;
	worker.postMessage({ init: { module, glueUrl, baseURI } });
	return worker;
}

// Set by Rust's panic hook inside an isolate, just before the panic traps.
let lastPanic;
export function isolatePanic(message) {
	lastPanic = message;
}

if (typeof WorkerGlobalScope !== 'undefined' && self instanceof WorkerGlobalScope && self.name === 'crossthreads-isolate') {
	globalThis.crossthreadsIsolate = true; // read by crossthreads::is_isolate()
	let glue;
	self.onmessage = ({ data }) => {
		if (data.init) {
			globalThis.crossthreadsBaseURI = data.init.baseURI;
			glue = import(data.init.glueUrl).then(async (g) => {
				await g.default({ module_or_path: data.init.module });
				return g;
			});
			return;
		}
		glue.then((g) => {
			const { trampoline, f, input } = data.run;
			const output = g.__crossthreads_isolate_run(trampoline, f, input);
			postMessage({ output }, [output.buffer]);
		}).catch((e) => postMessage({ error: lastPanic ?? String(e?.message ?? e) }));
	};
}

// ---- Shared helpers ----------------------------------------------------------------------

// Resolves on the next macrotask. A MessageChannel avoids the clamp nested setTimeouts get.
export function macrotask() {
	return new Promise((resolve) => {
		const { port1, port2 } = new MessageChannel();
		port1.onmessage = () => {
			port1.close();
			resolve();
		};
		port2.postMessage(null);
	});
}

export function hardwareConcurrency() {
	return globalThis.navigator?.hardwareConcurrency ?? 1;
}

// The URL of the app's wasm-bindgen glue. Rust calls this through a shim defined in the
// glue, so the glue is the first script on the stack that isn't this file.
export function glueUrl() {
	const urls = (new Error().stack ?? '').match(/(?:https?|file):\/\/[^\s()@]+?\.m?js(?=:\d|\)|\s|$)/g) ?? [];
	const url = urls.find((u) => u !== import.meta.url);
	if (!url) throw new Error('crossthreads: could not find the wasm-bindgen JS file from the call stack');
	return url;
}
