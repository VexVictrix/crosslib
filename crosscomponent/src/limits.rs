//! Enforces [`Config::fuel`](crate::Config::fuel), [`Config::max_memory`](crate::Config::max_memory)
//! and [`Config::timeout`](crate::Config::timeout) on engines that can't, such as browsers,
//! by rewriting core modules before they are instantiated:
//!
//! - **Memory:** every memory the module defines gets its maximum lowered to the limit, so
//!   `memory.grow` past it fails (returns -1) as it does under wasmtime's limiter.
//! - **Fuel:** a mutable `i64` global, exported as [`FUEL_EXPORT`], starts at the budget. At
//!   the start of every straight-line run of instructions the run's length is subtracted,
//!   and the module traps (`unreachable`) once it goes negative. Every loop iteration and
//!   every call starts a new run, so a guest can't run forever. The host refuels a module
//!   by setting the global, and recognises "out of fuel" by a negative value after a trap.
//! - **Time:** a second counter, exported as [`TICKS_EXPORT`], is charged the same way. When
//!   it goes negative the module calls its imported [`CHECK_IMPORT`] function, which resets
//!   the counter and returns non-zero once the deadline has passed; the module then traps.
//!   So the clock is read about every [`TICK_INTERVAL`] instructions. Adding the import
//!   shifts the module's own function indices by one, which the rewrite takes care of.

use wasm_encoder::{
	BlockType, ConstExpr, EntityType, ExportKind, ExportSection, Function, GlobalSection, GlobalType, ImportSection,
	Instruction, MemorySection, Module, SectionId, TypeSection, ValType,
	reencode::{Error as ReencodeError, Reencode, utils},
};
use wasmparser::{Operator, Parser, Payload};

/// Name of the exported fuel global of a metered module.
pub const FUEL_EXPORT: &str = "crosscomponent:fuel";
/// Name of the exported tick counter of a module with time checks.
pub const TICKS_EXPORT: &str = "crosscomponent:ticks";
/// `(module, name)` of the imported `() -> i32` function that checks the deadline.
pub const CHECK_IMPORT: (&str, &str) = ("crosscomponent", "check");
/// Instructions between deadline checks.
pub const TICK_INTERVAL: i64 = 1_000_000;

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
	pub fuel: Option<u64>,
	pub max_memory: Option<usize>,
	/// Whether to add time checks (the deadline itself lives with the host).
	pub timeout: bool,
}

impl Limits {
	pub fn is_unlimited(&self) -> bool {
		self.fuel.is_none() && self.max_memory.is_none() && !self.timeout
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
			Payload::TypeSection(s) => {
				scan.has_types = true;
				for group in s {
					scan.types += group.map_err(|e| e.to_string())?.types().len() as u32;
				}
			}
			Payload::ImportSection(s) => {
				scan.has_imports = true;
				for imports in s {
					for import in imports.map_err(|e| e.to_string())? {
						let (_, import) = import.map_err(|e| e.to_string())?;
						match import.ty {
							wasmparser::TypeRef::Global(_) => scan.globals += 1,
							wasmparser::TypeRef::Func(_) | wasmparser::TypeRef::FuncExact(_) => scan.funcs += 1,
							_ => {}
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
					let name = e.map_err(|e| e.to_string())?.name;
					if name == FUEL_EXPORT || name == TICKS_EXPORT {
						return Err(format!("module already exports {name}"));
					}
				}
			}
			Payload::CodeSectionStart { .. } => scan.has_code = true,
			_ => {}
		}
	}
	let fuel = limits.fuel.filter(|_| scan.has_code).map(|f| (scan.globals, f.min(i64::MAX as u64) as i64));
	let clock = (limits.timeout && scan.has_code).then(|| Clock {
		ticks_global: scan.globals + fuel.is_some() as u32,
		check_func: scan.funcs,
		check_type: scan.types,
	});
	let mut meter = Meter {
		fuel,
		clock,
		max_memory: limits.max_memory.map(|m| m as u64),
		types_done: scan.has_types,
		imports_done: scan.has_imports,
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
	types: u32,
	funcs: u32,
	globals: u32,
	has_types: bool,
	has_imports: bool,
	has_globals: bool,
	has_exports: bool,
	has_code: bool,
}

/// Where a module's time checks live.
#[derive(Clone, Copy)]
struct Clock {
	ticks_global: u32,
	/// The imported check function's index: right after the other imported functions, so
	/// the module's own functions move up by one.
	check_func: u32,
	check_type: u32,
}

struct Meter {
	/// The fuel global's index and initial value, if the module is metered.
	fuel: Option<(u32, i64)>,
	clock: Option<Clock>,
	max_memory: Option<u64>,
	/// Whether each section has been written (or will be, by the parser).
	types_done: bool,
	imports_done: bool,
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
	fn metered(&self) -> bool {
		self.fuel.is_some() || self.clock.is_some()
	}

	fn add_types(&self, types: &mut TypeSection) {
		if self.clock.is_some() {
			types.ty().function([], [ValType::I32]);
		}
	}

	fn add_imports(&self, imports: &mut ImportSection) {
		if let Some(c) = self.clock {
			imports.import(CHECK_IMPORT.0, CHECK_IMPORT.1, EntityType::Function(c.check_type));
		}
	}

	fn add_globals(&self, globals: &mut GlobalSection) {
		let counter = |globals: &mut GlobalSection, initial: i64| {
			globals.global(GlobalType { val_type: ValType::I64, mutable: true, shared: false }, &ConstExpr::i64_const(initial));
		};
		if let Some((_, initial)) = self.fuel {
			counter(globals, initial);
		}
		if self.clock.is_some() {
			counter(globals, TICK_INTERVAL);
		}
	}

	fn add_exports(&self, exports: &mut ExportSection) {
		if let Some((g, _)) = self.fuel {
			exports.export(FUEL_EXPORT, ExportKind::Global, g);
		}
		if let Some(c) = self.clock {
			exports.export(TICKS_EXPORT, ExportKind::Global, c.ticks_global);
		}
	}

	/// Subtracts `cost` from the counters: traps when out of fuel, and checks the deadline
	/// (trapping if it passed) when the tick counter runs out.
	fn charge(&self, f: &mut Function, cost: usize) {
		let decrement = |f: &mut Function, g: u32| {
			f.instruction(&Instruction::GlobalGet(g))
				.instruction(&Instruction::I64Const(cost as i64))
				.instruction(&Instruction::I64Sub)
				.instruction(&Instruction::GlobalSet(g))
				.instruction(&Instruction::GlobalGet(g))
				.instruction(&Instruction::I64Const(0))
				.instruction(&Instruction::I64LtS)
				.instruction(&Instruction::If(BlockType::Empty));
		};
		if let Some((g, _)) = self.fuel {
			decrement(f, g);
			f.instruction(&Instruction::Unreachable).instruction(&Instruction::End);
		}
		if let Some(c) = self.clock {
			decrement(f, c.ticks_global);
			f.instruction(&Instruction::Call(c.check_func))
				.instruction(&Instruction::If(BlockType::Empty))
				.instruction(&Instruction::Unreachable)
				.instruction(&Instruction::End)
				.instruction(&Instruction::End);
		}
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

	/// The module's own functions move up by one to make room for the imported check.
	fn function_index(&mut self, func: u32) -> Result<u32, ReencodeError<String>> {
		Ok(match self.clock {
			Some(c) if func >= c.check_func => func + 1,
			_ => func,
		})
	}

	fn parse_type_section(
		&mut self,
		types: &mut TypeSection,
		section: wasmparser::TypeSectionReader<'_>,
	) -> Result<(), ReencodeError<String>> {
		utils::parse_type_section(self, types, section)?;
		self.add_types(types);
		Ok(())
	}

	fn parse_import_section(
		&mut self,
		imports: &mut ImportSection,
		section: wasmparser::ImportSectionReader<'_>,
	) -> Result<(), ReencodeError<String>> {
		utils::parse_import_section(self, imports, section)?;
		self.add_imports(imports);
		Ok(())
	}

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
		self.add_globals(globals);
		Ok(())
	}

	fn parse_export_section(
		&mut self,
		exports: &mut ExportSection,
		section: wasmparser::ExportSectionReader<'_>,
	) -> Result<(), ReencodeError<String>> {
		utils::parse_export_section(self, exports, section)?;
		self.add_exports(exports);
		Ok(())
	}

	/// Adds the sections a module lacks, in their required place.
	fn intersperse_section_hook(
		&mut self,
		module: &mut Module,
		_after: Option<SectionId>,
		before: Option<SectionId>,
	) -> Result<(), ReencodeError<String>> {
		if !self.metered() {
			return Ok(());
		}
		let before = before.map_or(u8::MAX, rank);
		if !self.types_done && before > rank(SectionId::Type) {
			let mut types = TypeSection::new();
			self.add_types(&mut types);
			module.section(&types);
			self.types_done = true;
		}
		if !self.imports_done && before > rank(SectionId::Import) {
			let mut imports = ImportSection::new();
			self.add_imports(&mut imports);
			module.section(&imports);
			self.imports_done = true;
		}
		if !self.globals_done && before > rank(SectionId::Global) {
			let mut globals = GlobalSection::new();
			self.add_globals(&mut globals);
			module.section(&globals);
			self.globals_done = true;
		}
		if !self.exports_done && before > rank(SectionId::Export) {
			let mut exports = ExportSection::new();
			self.add_exports(&mut exports);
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
		if !self.metered() {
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
		let (mut store, inst) = instantiate(LOOP, Limits { fuel: Some(10_000), ..Limits::default() });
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
		let wasm = apply(&wasm, Limits { fuel: Some(1000), ..Limits::default() }).unwrap();
		wasmparser::Validator::new().validate_all(&wasm).unwrap();
		let engine = Engine::default();
		let module = WModule::new(&engine, &wasm).unwrap();
		assert!(module.exports().any(|e| e.name() == FUEL_EXPORT));
		let mut store = Store::new(&engine, ());
		assert!(Instance::new(&mut store, &module, &[]).is_err(), "the start function should run out of fuel");
	}

	#[test]
	fn time_checks_shift_function_indices() {
		use std::sync::{
			Arc,
			atomic::{AtomicU32, Ordering},
		};
		use wasmtime::{Func, Linker};
		let wat = r#"(module
			(import "env" "seven" (func $seven (result i32)))
			(func $helper (result i32) (call $seven))
			(table 1 funcref)
			(elem (i32.const 0) $helper)
			(func (export "direct") (result i32) (call $helper))
			(func (export "indirect") (result i32) (call_indirect (result i32) (i32.const 0)))
			(func (export "forever") (loop $l (br $l))))"#;
		let wasm = apply(&wat::parse_str(wat).unwrap(), Limits { timeout: true, ..Limits::default() }).unwrap();
		wasmparser::Validator::new().validate_all(&wasm).unwrap();
		let engine = Engine::default();
		let module = WModule::new(&engine, &wasm).unwrap();
		let mut store = Store::new(&engine, ());
		let mut linker = Linker::new(&engine);
		linker.func_wrap("env", "seven", || 7i32).unwrap();
		// The "deadline" passes on the third check.
		let checks = Arc::new(AtomicU32::new(0));
		let c = checks.clone();
		let check = Func::wrap(&mut store, move || (c.fetch_add(1, Ordering::Relaxed) >= 2) as i32);
		linker.define(&store, CHECK_IMPORT.0, CHECK_IMPORT.1, check).unwrap();
		let inst = linker.instantiate(&mut store, &module).unwrap();
		assert_eq!(inst.get_typed_func::<(), i32>(&mut store, "direct").unwrap().call(&mut store, ()).unwrap(), 7);
		assert_eq!(inst.get_typed_func::<(), i32>(&mut store, "indirect").unwrap().call(&mut store, ()).unwrap(), 7);
		let trap = inst.get_typed_func::<(), ()>(&mut store, "forever").unwrap().call(&mut store, ()).unwrap_err();
		assert_eq!(trap.downcast_ref::<wasmtime::Trap>(), Some(&wasmtime::Trap::UnreachableCodeReached));
		assert_eq!(checks.load(Ordering::Relaxed), 3);
		assert!(inst.get_global(&mut store, TICKS_EXPORT).is_some());
	}

	#[test]
	fn memory_capped() {
		let wat = r#"(module (memory (export "m") 1)
			(func (export "grow") (param i32) (result i32) (memory.grow (local.get 0))))"#;
		let (mut store, inst) = instantiate(wat, Limits { max_memory: Some(4 << 16), ..Limits::default() });
		let grow = inst.get_typed_func::<i32, i32>(&mut store, "grow").unwrap();
		assert_eq!(grow.call(&mut store, 3).unwrap(), 1);
		assert_eq!(grow.call(&mut store, 1).unwrap(), -1);

		let big = wat::parse_str("(module (memory 10))").unwrap();
		assert!(apply(&big, Limits { max_memory: Some(4 << 16), ..Limits::default() }).is_err());
	}
}
