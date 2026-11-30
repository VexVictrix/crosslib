//! Enforces [`Config::fuel`](crate::Config::fuel) and [`Config::max_memory`](crate::Config::max_memory)
//! on engines that can't, such as browsers, by rewriting core modules before they are
//! instantiated:
//!
//! - **Memory:** every memory the module defines gets its maximum lowered to the limit, so
//!   `memory.grow` past it fails (returns -1) as it does under wasmtime's limiter.
//! - **Fuel:** a mutable `i64` global, exported as [`FUEL_EXPORT`], starts at the budget. At
//!   the start of every straight-line run of instructions the run's length is subtracted,
//!   and the module traps (`unreachable`) once it goes negative. Every loop iteration and
//!   every call starts a new run, so a guest can't run forever. The host refuels a module
//!   by setting the global, and recognises "out of fuel" by a negative value after a trap.

use wasm_encoder::{
	BlockType, ConstExpr, ExportKind, ExportSection, Function, GlobalSection, GlobalType, Instruction, MemorySection,
	Module, SectionId, ValType,
	reencode::{Error as ReencodeError, Reencode, utils},
};
use wasmparser::{Operator, Parser, Payload};

/// Name of the exported fuel global of a metered module.
pub const FUEL_EXPORT: &str = "crosscomponent:fuel";

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
	pub fuel: Option<u64>,
	pub max_memory: Option<usize>,
}

impl Limits {
	pub fn is_unlimited(&self) -> bool {
		self.fuel.is_none() && self.max_memory.is_none()
	}
}

/// Rewrites core module `wasm` to enforce `limits`.
pub fn apply(wasm: &[u8], limits: Limits) -> Result<Vec<u8>, String> {
	if limits.is_unlimited() {
		return Ok(wasm.to_vec());
	}
	let mut scan = Scan::default();
	for payload in Parser::new(0).parse_all(wasm) {
		match payload.map_err(|e| e.to_string())? {
			Payload::ImportSection(s) => {
				for imports in s {
					for import in imports.map_err(|e| e.to_string())? {
						let (_, import) = import.map_err(|e| e.to_string())?;
						if matches!(import.ty, wasmparser::TypeRef::Global(_)) {
							scan.globals += 1;
						}
					}
				}
			}
			Payload::GlobalSection(s) => {
				scan.globals += s.count();
				scan.has_globals = true;
			}
			Payload::ExportSection(s) => {
				scan.has_exports = true;
				for e in s {
					if e.map_err(|e| e.to_string())?.name == FUEL_EXPORT {
						return Err(format!("module already exports {FUEL_EXPORT}"));
					}
				}
			}
			Payload::CodeSectionStart { .. } => scan.has_code = true,
			_ => {}
		}
	}
	let mut meter = Meter {
		fuel_global: limits.fuel.filter(|_| scan.has_code).map(|_| scan.globals),
		initial: limits.fuel.map_or(0, |f| f.min(i64::MAX as u64) as i64),
		max_memory: limits.max_memory.map(|m| m as u64),
		globals_done: scan.has_globals,
		exports_done: scan.has_exports,
	};
	let mut module = Module::new();
	meter.parse_core_module(&mut module, Parser::new(0), wasm).map_err(|e| match e {
		ReencodeError::UserError(m) => m,
		e => e.to_string(),
	})?;
	Ok(module.finish())
}

#[derive(Default)]
struct Scan {
	globals: u32,
	has_globals: bool,
	has_exports: bool,
	has_code: bool,
}

struct Meter {
	/// Index of the fuel global, if the module is metered.
	fuel_global: Option<u32>,
	initial: i64,
	max_memory: Option<u64>,
	/// Whether the global / export section has been written (or will be, by the parser).
	globals_done: bool,
	exports_done: bool,
}

/// Position of a section in a module's required order.
fn rank(id: SectionId) -> u8 {
	match id {
		SectionId::Type => 1,
		SectionId::Import => 2,
		SectionId::Function => 3,
		SectionId::Table => 4,
		SectionId::Memory => 5,
		SectionId::Tag => 6,
		SectionId::Global => 7,
		SectionId::Export => 8,
		SectionId::Start => 9,
		SectionId::Element => 10,
		SectionId::DataCount => 11,
		SectionId::Code => 12,
		SectionId::Data => 13,
		_ => 0,
	}
}

impl Meter {
	fn add_fuel_global(&self, globals: &mut GlobalSection) {
		globals.global(
			GlobalType { val_type: ValType::I64, mutable: true, shared: false },
			&ConstExpr::i64_const(self.initial),
		);
	}

	/// Subtracts `cost` from the fuel global and traps if it went negative.
	fn charge(&self, f: &mut Function, cost: usize) {
		let Some(g) = self.fuel_global else { return };
		f.instruction(&Instruction::GlobalGet(g))
			.instruction(&Instruction::I64Const(cost as i64))
			.instruction(&Instruction::I64Sub)
			.instruction(&Instruction::GlobalSet(g))
			.instruction(&Instruction::GlobalGet(g))
			.instruction(&Instruction::I64Const(0))
			.instruction(&Instruction::I64LtS)
			.instruction(&Instruction::If(BlockType::Empty))
			.instruction(&Instruction::Unreachable)
			.instruction(&Instruction::End);
	}
}

/// Operators that end a straight-line run: anything that branches, calls, or starts or
/// ends a block (so the next run is charged inside it, e.g. once per loop iteration).
fn ends_run(op: &Operator) -> bool {
	use Operator::*;
	matches!(
		op,
		Block { .. }
			| Loop { .. }
			| If { .. }
			| Else | End
			| Br { .. }
			| BrIf { .. }
			| BrTable { .. }
			| Return | Unreachable
			| Call { .. }
			| CallIndirect { .. }
			| CallRef { .. }
			| ReturnCall { .. }
			| ReturnCallIndirect { .. }
			| ReturnCallRef { .. }
			| Throw { .. }
			| ThrowRef | Rethrow { .. }
			| Try { .. }
			| Catch { .. }
			| CatchAll | Delegate { .. }
			| TryTable { .. }
			| BrOnNull { .. }
			| BrOnNonNull { .. }
			| BrOnCast { .. }
			| BrOnCastFail { .. }
	)
}

impl Reencode for Meter {
	type Error = String;

	fn parse_memory_section(
		&mut self,
		memories: &mut MemorySection,
		section: wasmparser::MemorySectionReader<'_>,
	) -> Result<(), ReencodeError<String>> {
		for memory in section {
			let mut ty = self.memory_type(memory?)?;
			if let Some(max_bytes) = self.max_memory {
				let page = 1u64 << ty.page_size_log2.unwrap_or(16);
				let max_pages = max_bytes / page;
				if ty.minimum > max_pages {
					return Err(ReencodeError::UserError(format!(
						"module needs at least {} bytes of memory, over the {max_bytes}-byte limit",
						ty.minimum * page
					)));
				}
				ty.maximum = Some(ty.maximum.map_or(max_pages, |m| m.min(max_pages)));
			}
			memories.memory(ty);
		}
		Ok(())
	}

	fn parse_global_section(
		&mut self,
		globals: &mut GlobalSection,
		section: wasmparser::GlobalSectionReader<'_>,
	) -> Result<(), ReencodeError<String>> {
		utils::parse_global_section(self, globals, section)?;
		if self.fuel_global.is_some() {
			self.add_fuel_global(globals);
		}
		Ok(())
	}

	fn parse_export_section(
		&mut self,
		exports: &mut ExportSection,
		section: wasmparser::ExportSectionReader<'_>,
	) -> Result<(), ReencodeError<String>> {
		utils::parse_export_section(self, exports, section)?;
		if let Some(g) = self.fuel_global {
			exports.export(FUEL_EXPORT, ExportKind::Global, g);
		}
		Ok(())
	}

	fn intersperse_section_hook(
		&mut self,
		module: &mut Module,
		_after: Option<SectionId>,
		before: Option<SectionId>,
	) -> Result<(), ReencodeError<String>> {
		let Some(g) = self.fuel_global else { return Ok(()) };
		let before = before.map_or(u8::MAX, rank);
		if !self.globals_done && before > rank(SectionId::Global) {
			let mut globals = GlobalSection::new();
			self.add_fuel_global(&mut globals);
			module.section(&globals);
			self.globals_done = true;
		}
		if !self.exports_done && before > rank(SectionId::Export) {
			let mut exports = ExportSection::new();
			exports.export(FUEL_EXPORT, ExportKind::Global, g);
			module.section(&exports);
			self.exports_done = true;
		}
		Ok(())
	}

	fn parse_function_body(
		&mut self,
		code: &mut wasm_encoder::CodeSection,
		func: wasmparser::FunctionBody<'_>,
	) -> Result<(), ReencodeError<String>> {
		if self.fuel_global.is_none() {
			return utils::parse_function_body(self, code, func);
		}
		let mut f = self.new_function_with_parsed_locals(&func)?;
		let mut reader = func.get_operators_reader()?;
		let mut run = Vec::new();
		while !reader.eof() {
			let op = reader.read()?;
			let ends = ends_run(&op);
			run.push(self.instruction(op)?);
			if ends {
				self.charge(&mut f, run.len());
				for i in run.drain(..) {
					f.instruction(&i);
				}
			}
		}
		// A body always ends with `end`, so nothing is left over.
		debug_assert!(run.is_empty());
		code.function(&f);
		Ok(())
	}
}

#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
mod tests {
	use super::*;
	use wasmtime::{Engine, Instance, Module as WModule, Store, Val};

	fn instantiate(wat: &str, limits: Limits) -> (Store<()>, Instance) {
		let wasm = apply(&wat::parse_str(wat).unwrap(), limits).unwrap();
		wasmparser::Validator::new().validate_all(&wasm).unwrap();
		let engine = Engine::default();
		let module = WModule::new(&engine, &wasm).unwrap();
		let mut store = Store::new(&engine, ());
		let instance = Instance::new(&mut store, &module, &[]).unwrap();
		(store, instance)
	}

	fn fuel(store: &mut Store<()>, instance: &Instance) -> i64 {
		match instance.get_global(&mut *store, FUEL_EXPORT).unwrap().get(&mut *store) {
			Val::I64(v) => v,
			v => panic!("{v:?}"),
		}
	}

	const LOOP: &str = r#"(module
		(func (export "count") (param i32) (result i32) (local i32)
			(loop $l
				(local.set 1 (i32.add (local.get 1) (i32.const 1)))
				(br_if $l (i32.lt_u (local.get 1) (local.get 0))))
			(local.get 1))
		(func (export "forever") (loop $l (br $l))))"#;

	#[test]
	fn fuel_runs_out_in_loops() {
		let (mut store, inst) = instantiate(LOOP, Limits { fuel: Some(10_000), max_memory: None });
		let count = inst.get_typed_func::<i32, i32>(&mut store, "count").unwrap();
		assert_eq!(count.call(&mut store, 100).unwrap(), 100);
		let left = fuel(&mut store, &inst);
		assert!(left > 0 && left < 10_000 - 100 * 7, "{left}");

		let forever = inst.get_typed_func::<(), ()>(&mut store, "forever").unwrap();
		let trap = forever.call(&mut store, ()).unwrap_err();
		assert_eq!(trap.downcast_ref::<wasmtime::Trap>(), Some(&wasmtime::Trap::UnreachableCodeReached));
		assert!(fuel(&mut store, &inst) < 0);

		// Refueling makes it callable again.
		inst.get_global(&mut store, FUEL_EXPORT).unwrap().set(&mut store, Val::I64(10_000)).unwrap();
		assert_eq!(count.call(&mut store, 5).unwrap(), 5);
	}

	#[test]
	fn fuel_global_added_without_global_or_export_sections() {
		// No global or export section, and a start function that never returns.
		let wasm = wat::parse_str("(module (func (loop $l (br $l))) (start 0))").unwrap();
		let wasm = apply(&wasm, Limits { fuel: Some(1000), max_memory: None }).unwrap();
		wasmparser::Validator::new().validate_all(&wasm).unwrap();
		let engine = Engine::default();
		let module = WModule::new(&engine, &wasm).unwrap();
		assert!(module.exports().any(|e| e.name() == FUEL_EXPORT));
		let mut store = Store::new(&engine, ());
		assert!(Instance::new(&mut store, &module, &[]).is_err(), "the start function should run out of fuel");
	}

	#[test]
	fn memory_capped() {
		let wat = r#"(module (memory (export "m") 1)
			(func (export "grow") (param i32) (result i32) (memory.grow (local.get 0))))"#;
		let (mut store, inst) = instantiate(wat, Limits { fuel: None, max_memory: Some(4 << 16) });
		let grow = inst.get_typed_func::<i32, i32>(&mut store, "grow").unwrap();
		assert_eq!(grow.call(&mut store, 3).unwrap(), 1);
		assert_eq!(grow.call(&mut store, 1).unwrap(), -1);

		let big = wat::parse_str("(module (memory 10))").unwrap();
		assert!(apply(&big, Limits { fuel: None, max_memory: Some(4 << 16) }).is_err());
	}
}
