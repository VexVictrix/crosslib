//! Compiles `bindgen!` output for every supported kind of type (tests/wit/kitchen.wit) and
//! checks the conversions. The calls themselves are covered by tests/scenarios.

#![cfg(not(all(target_family = "wasm", target_os = "unknown")))]

use crosscomponent::{
	Config, Runtime, Val,
	typed::{FromVal, IntoVal},
};

crosscomponent::bindgen!({ path: "tests/wit/kitchen.wit", world: "kitchen" });

use test::kitchen::sink::{self, Color, Event, Item, Perms};

struct Host;

impl sink::Host for Host {
	fn take(&self, items: sink::Items, rt_: u32) -> Result<Result<Option<Event>, String>, String> {
		Ok(Ok(items.into_iter().next().map(Event::Created).or(Some(Event::Deleted(rt_ as u64)))))
	}
	fn nothing(&self) -> Result<(), String> {
		Ok(())
	}
}

fn item() -> Item {
	Item {
		name: "box".into(),
		tags: vec!["a".into(), "b".into()],
		color: Color::LightGreen,
		perms: Perms { read: true, write: false, exec: true },
		pos: (-1, 2),
		note: None,
		type_: 7,
	}
}

#[test]
fn conversions_round_trip() {
	let rt = Runtime::new(Config::default()).unwrap();
	let cx = rt.typed_cx();
	let v = item().into_val(&cx).unwrap();
	let Val::Record(fields) = &v else { panic!("{v:?}") };
	let names: Vec<&str> = fields.iter().map(|(n, _)| n.as_str()).collect();
	assert_eq!(names, ["name", "tags", "color", "perms", "pos", "note", "type"]);
	assert_eq!(fields[2].1, Val::Enum("light-green".into()));
	assert_eq!(fields[3].1, Val::Flags(vec!["read".into(), "exec".into()]));
	assert_eq!(Item::from_val(v).unwrap(), item());

	for e in [Event::Created(item()), Event::Deleted(9), Event::Cleared] {
		assert_eq!(Event::from_val(e.clone().into_val(&cx).unwrap()).unwrap(), e);
	}
	assert!(Color::from_val(Val::Enum("blue".into())).is_err());
}

#[test]
fn generated_api_has_the_expected_shape() {
	let mut rt = Runtime::new(Config::default()).unwrap();
	sink::add_to_runtime(&mut rt, std::sync::Arc::new(Host)).unwrap();
	// Interface and world-level exports, with the WIT parameter `rt` renamed to `rt_`.
	let _ = sink::Exports::take;
	let _ = sink::Exports::nothing;
	let _ = Exports::ping;
	assert_eq!(sink::NAME, "test:kitchen/sink@1.0.0");
}
