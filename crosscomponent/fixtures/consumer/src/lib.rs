wit_bindgen::generate!({ path: "../wit", world: "consumer" });

use exports::test::fixtures::app::Guest;
use test::fixtures::math::{Point, Shape, add, area, greet, translate};

struct Consumer;

impl Guest for Consumer {
	fn run() -> String {
		let p = translate(Point { x: 2, y: 3 }, 4);
		format!(
			"{} {} ({}, {}) {:?} {:?}",
			add(40, 2),
			greet("consumer"),
			p.x,
			p.y,
			area(Shape::Rect(p)),
			area(Shape::Empty),
		)
	}
}

export!(Consumer);
