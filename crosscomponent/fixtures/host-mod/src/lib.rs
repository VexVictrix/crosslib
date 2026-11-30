//! Uses the host-defined `entity` resource.
wit_bindgen::generate!({ path: "../wit", world: "host-mod" });

use std::cell::RefCell;
use test::fixtures::game::{Entity, count, despawn};

thread_local! {
	static KEPT: RefCell<Vec<Entity>> = const { RefCell::new(Vec::new()) };
}

struct Mod;

impl exports::test::fixtures::app::Guest for Mod {
	fn run() -> String {
		let before = count();
		let a = Entity::new("a");
		let x = a.move_by(5);
		let b = Entity::spawn(10);
		let y = b.move_by(-3);
		let n1 = count() - before;
		despawn(b);
		let n2 = count() - before;
		let name = a.name();
		drop(a);
		let n3 = count() - before;
		format!("{name} x={x} y={y} counts={n1},{n2},{n3}")
	}
}

impl exports::test::fixtures::keeper::Guest for Mod {
	fn keep(n: u32) {
		KEPT.with(|k| k.borrow_mut().extend((0..n).map(|i| Entity::spawn(i as i32))));
	}
	fn handoff() -> Entity {
		Entity::new("handed")
	}
	fn inspect(e: &Entity) -> String {
		format!("{} at {}", e.name(), e.move_by(0))
	}
}

export!(Mod);
