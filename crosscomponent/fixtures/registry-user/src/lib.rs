//! Gives `counter`s to the host and takes one back.
wit_bindgen::generate!({ path: "../wit", world: "registry-user" });

use test::fixtures::{
	counters::Counter,
	registry::{deposit, peek, withdraw},
};

struct User;

impl exports::test::fixtures::app::Guest for User {
	fn run() -> String {
		let a = Counter::new(5);
		a.increment();
		let n1 = deposit(a);
		let n2 = deposit(Counter::new(10));
		let seen = peek(&Counter::new(1));
		let back = withdraw().map(|c| c.get());
		format!("held={n1},{n2} seen={seen} back={back:?}")
	}
}

export!(User);
