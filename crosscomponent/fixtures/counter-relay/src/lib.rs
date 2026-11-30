//! Passes `counter`s owned by `counter-provider` along to its own callers.
wit_bindgen::generate!({ path: "../wit", world: "counter-relay" });

use test::fixtures::counters::Counter;

struct Relay;

impl exports::test::fixtures::relay::Guest for Relay {
	fn make(start: u32) -> Counter {
		Counter::new(start)
	}
	fn bump(c: &Counter) -> u32 {
		c.increment()
	}
	fn total(cs: Vec<Counter>) -> u32 {
		cs.iter().map(|c| c.get()).sum()
	}
}

export!(Relay);
