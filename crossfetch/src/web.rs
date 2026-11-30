//! Browser backend. JS values can't leave the thread that made them, so the request runs as
//! a local task on the calling thread's event loop and the result comes back over a
//! channel. That keeps the future returned by `fetch` `Send`, so it can be awaited from
//! tasks that move between threads (e.g. a Web Worker pool).

use crate::Error;
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen]
extern "C" {
	// The global `fetch`, available on both `Window` and `WorkerGlobalScope`.
	#[wasm_bindgen(js_name = fetch)]
	fn fetch_js(url: &str) -> js_sys::Promise;
}

#[wasm_bindgen(inline_js = r#"
// Relative URLs resolve against the page, also inside workers (whose own URL is their
// script's). Workers started by crossthreads are given the page URL as `crossthreadsBaseURI`.
export function resolveUrl(url) {
	const base = globalThis.document?.baseURI ?? globalThis.crossthreadsBaseURI ?? globalThis.location.href;
	return new URL(url, base).href;
}
"#)]
extern "C" {
	#[wasm_bindgen(js_name = resolveUrl, catch)]
	fn resolve_url(url: &str) -> Result<String, JsValue>;
}

pub async fn fetch(url: &str) -> Result<Vec<u8>, Error> {
	let (tx, rx) = futures_channel::oneshot::channel();
	let url = url.to_owned();
	wasm_bindgen_futures::spawn_local(async move {
		let _ = tx.send(fetch_here(&url).await); // the caller may have stopped waiting
	});
	rx.await.unwrap_or_else(|_| Err(Error::Network("the fetch task was dropped".into())))
}

async fn fetch_here(url: &str) -> Result<Vec<u8>, Error> {
	let url = resolve_url(url).map_err(js_err)?;
	let res: web_sys::Response = JsFuture::from(fetch_js(&url)).await.map_err(js_err)?.unchecked_into();
	if !res.ok() {
		return Err(Error::Status(res.status()));
	}
	let buf = JsFuture::from(res.array_buffer().map_err(js_err)?).await.map_err(js_err)?;
	Ok(js_sys::Uint8Array::new(&buf).to_vec())
}

fn js_err(value: JsValue) -> Error {
	let msg = match value.dyn_ref::<js_sys::Error>() {
		Some(e) => e.message().into(),
		None => format!("{value:?}"),
	};
	Error::Network(msg)
}
