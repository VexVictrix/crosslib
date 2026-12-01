wit_bindgen::generate!({ path: "../wit", world: "bench-consumer" });

use exports::test::fixtures::bench_run::Guest;
use test::fixtures::bench::{self, Vertex};

struct Consumer;

impl Guest for Consumer {
	fn run(kind: String, n: u32, size: u32) -> u32 {
		let size = size as usize;
		let bytes = vec![7u8; size];
		let text = "x".repeat(size);
		let vertices = vec![Vertex { x: 1.0, y: 2.0, z: 3.0, color: 4 }; size / 16];
		let names = vec!["name".to_string(); size / 4];
		let mut sum = 0u32;
		for i in 0..n {
			sum = sum.wrapping_add(match kind.as_str() {
				"noop" => bench::noop(i),
				"bytes" => bench::bytes(&bytes),
				"text" => bench::text(&text),
				"vertices" => bench::vertices(&vertices),
				"names" => bench::names(&names),
				_ => panic!("unknown kind {kind}"),
			});
		}
		sum
	}
}

export!(Consumer);
