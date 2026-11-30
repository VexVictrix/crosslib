//! Never returns: tests that the host can stop a runaway guest.
wit_bindgen::generate!({ path: "../wit", world: "spin" });

struct Spin;

impl exports::test::fixtures::app::Guest for Spin {
	fn run() -> String {
		let mut n: u64 = 0;
		loop {
			n = std::hint::black_box(n.wrapping_add(1));
		}
	}
}

export!(Spin);
