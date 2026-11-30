//! Gets `counter`s through `counter-relay`, which doesn't own them.
wit_bindgen::generate!({ path: "../wit", world: "relay-user" });

use test::fixtures::{
	counters::{Counter, live},
	relay::{bump, make, total},
};

struct User;

impl exports::test::fixtures::app::Guest for User {
	fn run() -> String {
		let before = live();
		let c = make(5);
		let bumped = bump(&c);
		let d = Counter::new(1);
		let sum = total(vec![c, d]);
		let after = live() - before;
		format!("bumped={bumped} total={sum} after={after}")
	}
}

export!(User);
