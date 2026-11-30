//! Allocates until memory runs out: tests the host's memory limit.
wit_bindgen::generate!({ path: "../wit", world: "hog" });

struct Hog;

impl exports::test::fixtures::app::Guest for Hog {
	fn run() -> String {
		let mut chunks: Vec<Vec<u8>> = Vec::new();
		loop {
			chunks.push(std::hint::black_box(vec![1u8; 1 << 20]));
			if chunks.len() > 4096 {
				return format!("allocated {} MiB", chunks.len());
			}
		}
	}
}

export!(Hog);
