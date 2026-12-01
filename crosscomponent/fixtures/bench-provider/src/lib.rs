wit_bindgen::generate!({ path: "../wit", world: "bench-provider" });

use exports::test::fixtures::bench::{Guest, Vertex};

struct Provider;

impl Guest for Provider {
	fn noop(x: u32) -> u32 {
		x
	}
	fn bytes(b: Vec<u8>) -> u32 {
		b.len() as u32
	}
	fn text(s: String) -> u32 {
		s.len() as u32
	}
	fn vertices(vs: Vec<Vertex>) -> u32 {
		vs.len() as u32
	}
	fn names(ns: Vec<String>) -> u32 {
		ns.len() as u32
	}
}

export!(Provider);
