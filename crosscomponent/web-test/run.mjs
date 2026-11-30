// Serves crosscomponent/ and runs web-test/index.html in headless Chromium (Playwright).
// Exits non-zero if any scenario fails. Run ./build.sh first.
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { chromium } = require("playwright");
const root = fileURLToPath(new URL("..", import.meta.url));
const types = { ".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm", ".json": "application/json" };

const server = createServer(async (req, res) => {
	const path = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname));
	try {
		const body = await readFile(join(root, path));
		res.writeHead(200, { "content-type": types[extname(path)] ?? "application/octet-stream" });
		res.end(body);
	} catch {
		res.writeHead(404).end();
	}
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
// Flags: --runtime (import jco's runtime instead of bundling it), --bench (time loads and
// calls instead of running the scenarios), --reload (run the page a second time in the same
// browser profile, so the persistent transpile cache is warm), --lean (the build without the
// transpiler, on pre-transpiled fixtures).
const query = ["runtime", "bench", "lean"].filter((f) => process.argv.includes(`--${f}`)).join("&");
const url = `http://127.0.0.1:${server.address().port}/web-test/index.html?${query}`;

const browser = await chromium.launch({ args: ["--js-flags=--expose-gc"] });
const page = await browser.newPage();
page.on("console", (m) => process.env.VERBOSE && console.log(`[console.${m.type()}] ${m.text()}`));
page.on("pageerror", (e) => console.log(`[pageerror] ${e.stack ?? e}`));
let failed = false;
for (const visit of process.argv.includes("--reload") ? ["first visit", "second visit"] : [null]) {
	await page.goto(url);
	await page.waitForFunction(() => window.testReport !== undefined, null, { timeout: 120_000 });
	const report = await page.evaluate(() => window.testReport);
	if (visit) console.log(`== ${visit}`);
	console.log(report.trim());
	failed ||= /FAIL/.test(report);
}
await browser.close();
server.close();
process.exit(failed ? 1 : 0);
