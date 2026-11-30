//! Uses `counter` resources from `counter-provider`.
wit_bindgen::generate!({ path: "../wit", world: "counter-user" });

use std::cell::RefCell;
use test::fixtures::counters::{Counter, consume, live, split};

thread_local! {
	static HELD: RefCell<Vec<Counter>> = const { RefCell::new(Vec::new()) };
}

struct User;

impl exports::test::fixtures::app::Guest for User {
	fn run() -> String {
		let before = live();
		let a = Counter::new(1);
		a.increment();
		let b = Counter::new(10);
		let merged = Counter::merge(&a, &b);
		let alive = live() - before;
		let consumed = consume(merged);
		let (list, extra) = split(&a);
		let sum: u32 = list.iter().map(|c| c.get()).sum::<u32>() + extra.as_ref().map_or(0, |c| c.get());
		let a_value = a.get();
		drop((a, b, list, extra));
		let after = live() - before;
		format!("a={a_value} alive={alive} consumed={consumed} split={sum} after={after}")
	}
}

impl exports::test::fixtures::holder::Guest for User {
	fn hold(n: u32) {
		HELD.with(|h| h.borrow_mut().extend((0..n).map(Counter::new)));
	}
}

export!(User);
