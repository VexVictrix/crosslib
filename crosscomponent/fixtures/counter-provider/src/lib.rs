//! Exports the `counter` resource and counts how many are alive.
wit_bindgen::generate!({ path: "../wit", world: "counter-provider" });

use exports::test::fixtures::counters::{Counter, CounterBorrow, Guest, GuestCounter};
use std::{
	cell::Cell,
	sync::atomic::{AtomicU32, Ordering},
};

static LIVE: AtomicU32 = AtomicU32::new(0);

struct MyCounter(Cell<u32>);

impl MyCounter {
	fn create(v: u32) -> Self {
		LIVE.fetch_add(1, Ordering::Relaxed);
		MyCounter(Cell::new(v))
	}
}

impl Drop for MyCounter {
	fn drop(&mut self) {
		LIVE.fetch_sub(1, Ordering::Relaxed);
	}
}

impl GuestCounter for MyCounter {
	fn new(start: u32) -> Self {
		Self::create(start)
	}
	fn increment(&self) -> u32 {
		self.0.set(self.0.get() + 1);
		self.0.get()
	}
	fn get(&self) -> u32 {
		self.0.get()
	}
	fn merge(a: CounterBorrow<'_>, b: CounterBorrow<'_>) -> Counter {
		let sum = a.get::<MyCounter>().get() + b.get::<MyCounter>().get();
		Counter::new(Self::create(sum))
	}
}

struct Provider;

impl Guest for Provider {
	type Counter = MyCounter;

	fn live() -> u32 {
		LIVE.load(Ordering::Relaxed)
	}
	fn consume(c: Counter) -> u32 {
		c.get::<MyCounter>().get()
	}
	fn split(c: CounterBorrow<'_>) -> (Vec<Counter>, Option<Counter>) {
		let v = c.get::<MyCounter>().get();
		(
			vec![Counter::new(MyCounter::create(v)), Counter::new(MyCounter::create(2 * v))],
			Some(Counter::new(MyCounter::create(3 * v))),
		)
	}
}

export!(Provider);
