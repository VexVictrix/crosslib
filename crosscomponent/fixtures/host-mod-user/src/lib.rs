//! Takes an entity from `host-mod` and gives it to the host.
wit_bindgen::generate!({ path: "../wit", world: "host-mod-user" });

use test::fixtures::{
	keeper::{handoff, inspect},
	game::{count, despawn},
};

struct User;

impl exports::test::fixtures::app::Guest for User {
	fn run() -> String {
		let before = count();
		let e = handoff();
		let seen = inspect(&e);
		let held = count() - before;
		despawn(e);
		format!("{seen} held={held} after={}", count() - before)
	}
}

export!(User);
