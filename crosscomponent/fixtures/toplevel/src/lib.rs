//! Uses functions imported and exported at the top level of its world.
wit_bindgen::generate!({ path: "../wit", world: "toplevel" });

struct Top;

impl Guest for Top {
	fn run(x: u32) -> String {
		let scaled = scale(x);
		log_line(&format!("scaled {x} to {scaled}"));
		format!("{scaled}")
	}
}

export!(Top);
