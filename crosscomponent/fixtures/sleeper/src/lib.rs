//! Sleeps in WASI, for the milliseconds given as its first argument (30 seconds without
//! one): tests that a timeout also stops a guest that waits, and that sleeps really wait.
wit_bindgen::generate!({ path: "../wit", world: "spin" });

struct Sleeper;

impl exports::test::fixtures::app::Guest for Sleeper {
	fn run() -> String {
		let ms = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(30_000);
		std::thread::sleep(std::time::Duration::from_millis(ms));
		"woke".into()
	}
}

export!(Sleeper);
