//! Sleeps for 30 seconds in WASI: tests that a timeout also stops a guest that waits.
wit_bindgen::generate!({ path: "../wit", world: "spin" });

struct Sleeper;

impl exports::test::fixtures::app::Guest for Sleeper {
	fn run() -> String {
		std::thread::sleep(std::time::Duration::from_secs(30));
		"woke".into()
	}
}

export!(Sleeper);
