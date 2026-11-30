wit_bindgen::generate!({ path: "../wit", world: "provider" });

use exports::test::fixtures::math::{Guest, Point, Shape};
use test::fixtures::log::log;

struct Provider;

impl Guest for Provider {
	fn add(a: u32, b: u32) -> u32 {
		a.wrapping_add(b)
	}
	fn greet(name: String) -> String {
		log(&format!("greeting {name}"));
		format!("hello, {name}!")
	}
	fn translate(p: Point, dx: i32) -> Point {
		Point { x: p.x + dx, y: p.y }
	}
	fn area(s: Shape) -> Result<u64, String> {
		match s {
			Shape::Circle(r) => Ok(3 * r as u64 * r as u64),
			Shape::Rect(p) => Ok((p.x as i64 * p.y as i64).unsigned_abs()),
			Shape::Empty => Err("empty shape".into()),
		}
	}
}

export!(Provider);
