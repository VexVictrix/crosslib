//! compose <provider.wasm> <consumer.wasm> <out.wasm>: links the consumer's imports to the
//! provider's exports and exports the consumer's exports.
use wac_graph::{CompositionGraph, EncodeOptions, types::Package};

fn main() {
	let a: Vec<String> = std::env::args().collect();
	let mut g = CompositionGraph::new();
	let p = Package::from_file("provider", None, &a[1], g.types_mut()).unwrap();
	let c = Package::from_file("consumer", None, &a[2], g.types_mut()).unwrap();
	let p = g.register_package(p).unwrap();
	let c = g.register_package(c).unwrap();
	let pi = g.instantiate(p);
	let ci = g.instantiate(c);
	let iface = "test:fixtures/bench@0.1.0";
	let export = g.alias_instance_export(pi, iface).unwrap();
	g.set_instantiation_argument(ci, iface, export).unwrap();
	let run = "test:fixtures/bench-run@0.1.0";
	let out = g.alias_instance_export(ci, run).unwrap();
	g.export(out, run).unwrap();
	let bytes = g.encode(EncodeOptions::default()).unwrap();
	std::fs::write(&a[3], bytes).unwrap();
}
