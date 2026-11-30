//! Fetch local files and http(s) URLs as bytes, on native platforms and in the browser.

use std::fmt;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[path = "web.rs"]
mod imp;

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[path = "native.rs"]
mod imp;

/// Fetches `url` as bytes.
///
/// Natively, `http://` and `https://` URLs are downloaded and anything else is read
/// from disk (an optional `file://` prefix is stripped). In the browser, `url` is passed
/// to the global `fetch`, and relative paths resolve against the page URL, also inside
/// Web Workers started by crossthreads.
///
/// The returned future is `Send` on every platform. In the browser the request itself runs
/// on the event loop of the thread that first polls the future, so don't block that
/// thread (e.g. with `block_on` in a worker) while waiting for it.
pub async fn fetch(url: &str) -> Result<Vec<u8>, Error> {
	imp::fetch(url).await
}

/// Compile-time check that `fetch` stays `Send` on every target.
#[allow(dead_code)]
fn fetch_is_send() {
	fn send<T: Send>(_: &T) {}
	send(&fetch(""));
	send(&fetch_string(""));
}

/// Fetches `url` and decodes it as UTF-8.
pub async fn fetch_string(url: &str) -> Result<String, Error> {
	String::from_utf8(fetch(url).await?).map_err(|e| Error::Utf8(e.utf8_error()))
}

#[derive(Debug)]
pub enum Error {
	/// Reading a local file failed.
	Io(std::io::Error),
	/// The server answered with a non-2xx status code.
	Status(u16),
	/// The request could not be completed (DNS, connection, CORS, ...).
	Network(String),
	/// The response was not valid UTF-8 (only from [`fetch_string`]).
	Utf8(std::str::Utf8Error),
}

impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Error::Io(e) => write!(f, "io error: {e}"),
			Error::Status(code) => write!(f, "http status {code}"),
			Error::Network(msg) => write!(f, "network error: {msg}"),
			Error::Utf8(e) => write!(f, "invalid utf-8: {e}"),
		}
	}
}

impl std::error::Error for Error {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Error::Io(e) => Some(e),
			Error::Utf8(e) => Some(e),
			_ => None,
		}
	}
}

impl From<std::io::Error> for Error {
	fn from(e: std::io::Error) -> Self {
		Error::Io(e)
	}
}
