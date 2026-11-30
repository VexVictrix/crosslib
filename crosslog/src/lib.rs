//! Logging and printing that behaves the same on native platforms and in the browser.
//!
//! ```ignore
//! use crosslog::{prelude::*, println};
//! crosslog::init(Level::Info);
//! info!("hello");                    // file:line [INFO] hello
//! crosslog::init(Level::Debug);    // call again to change the level
//! ```

pub use log::{self, Level, LevelFilter, debug, error, info, trace, warn};

/// Log macros and level types. Import `println`/`eprintln` explicitly
/// (`use crosslog::println;`): a glob import would clash with std's prelude.
pub mod prelude {
	pub use log::{Level, LevelFilter, debug, error, info, trace, warn};
}

/// Anything that can be used as a level: a [`Level`] or a [`LevelFilter`].
pub trait ToLevelFilter {
	fn to_level_filter(self) -> LevelFilter;
}

impl ToLevelFilter for Level {
	fn to_level_filter(self) -> LevelFilter {
		Level::to_level_filter(&self)
	}
}

impl ToLevelFilter for LevelFilter {
	fn to_level_filter(self) -> LevelFilter {
		self
	}
}

struct Logger;

impl log::Log for Logger {
	fn enabled(&self, metadata: &log::Metadata) -> bool {
		metadata.level() <= log::max_level()
	}

	fn log(&self, record: &log::Record) {
		if !self.enabled(record.metadata()) {
			return;
		}
		imp::write(record.level(), &format!(
			"{}:{} [{}] {}",
			record.file().unwrap_or("?"),
			record.line().unwrap_or(0),
			record.level(),
			record.args(),
		));
	}

	fn flush(&self) {}
}

/// Installs the logger on the first call and sets the level on every call, so it
/// doubles as the way to change the level at runtime. `LevelFilter::Off` silences
/// all log output.
///
/// Natively, the `RUST_LOG` environment variable (`error`, `warn`, `info`, `debug`,
/// `trace` or `off`) overrides `level` on the first call only, so later calls still win.
pub fn init(level: impl ToLevelFilter) {
	let level = level.to_level_filter();
	if log::set_logger(&Logger).is_err() {
		return log::set_max_level(level);
	}
	#[cfg(all(target_family = "wasm", target_os = "unknown", feature = "panic-hook"))]
	console_error_panic_hook::set_once();
	log::set_max_level(env_level().unwrap_or(level));
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn env_level() -> Option<LevelFilter> {
	std::env::var("RUST_LOG").ok()?.parse().ok()
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
fn env_level() -> Option<LevelFilter> {
	None
}

/// The current level.
pub fn level() -> LevelFilter {
	log::max_level()
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod imp {
	use web_sys::console;

	pub fn write(level: log::Level, msg: &str) {
		let msg = msg.into();
		match level {
			log::Level::Error => console::error_1(&msg),
			log::Level::Warn => console::warn_1(&msg),
			log::Level::Info => console::info_1(&msg),
			log::Level::Debug | log::Level::Trace => console::debug_1(&msg),
		}
	}
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
mod imp {
	pub fn write(level: log::Level, msg: &str) {
		if level <= log::Level::Warn {
			eprintln!("{msg}");
		} else {
			println!("{msg}");
		}
	}
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub use std::{eprintln, println};

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[doc(hidden)]
pub mod __private {
	pub fn print(s: String) {
		web_sys::console::log_1(&s.into());
	}
	pub fn eprint(s: String) {
		web_sys::console::error_1(&s.into());
	}
}

/// `std::println!` natively, `console.log` in the browser.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[macro_export]
macro_rules! println {
	() => { $crate::__private::print(::std::string::String::new()) };
	($($arg:tt)*) => { $crate::__private::print(::std::format!($($arg)*)) };
}

/// `std::eprintln!` natively, `console.error` in the browser.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[macro_export]
macro_rules! eprintln {
	() => { $crate::__private::eprint(::std::string::String::new()) };
	($($arg:tt)*) => { $crate::__private::eprint(::std::format!($($arg)*)) };
}
