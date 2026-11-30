//! Reading what a component imports and exports, without loading it.

use crate::{Error, InterfaceName};
use wit_parser::{
	WorldItem, WorldKey,
	decoding::{DecodedWasm, decode},
};

/// What a component imports and exports: see [`inspect`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentInfo {
	/// Interfaces it imports, with their versions.
	pub imports: Vec<InterfaceName>,
	/// Interfaces it exports.
	pub exports: Vec<InterfaceName>,
	/// Functions it imports at the top level of its world.
	pub import_funcs: Vec<String>,
	/// Functions it exports at the top level of its world.
	pub export_funcs: Vec<String>,
}

impl ComponentInfo {
	/// Interfaces it imports that WASI doesn't provide: what the host or other components
	/// must supply.
	pub fn requires(&self) -> impl Iterator<Item = &InterfaceName> {
		self.imports.iter().filter(|i| !i.base.starts_with("wasi:"))
	}
}

/// Reads what a component imports and exports, without compiling or running it. Gives
/// the same answer on every target.
pub fn inspect(bytes: &[u8]) -> Result<ComponentInfo, Error> {
	let (resolve, world) = match decode(bytes).map_err(|e| Error::Invalid(format!("{e:#}")))? {
		DecodedWasm::Component(resolve, world) => (resolve, world),
		DecodedWasm::WitPackage(..) => return Err(Error::Invalid("a WIT package, not a component".into())),
	};
	let w = &resolve.worlds[world];
	let mut info = ComponentInfo::default();
	let split = |items: &mut dyn Iterator<Item = (&WorldKey, &WorldItem)>,
	             interfaces: &mut Vec<InterfaceName>,
	             funcs: &mut Vec<String>|
	 -> Result<(), Error> {
		for (key, item) in items {
			match item {
				WorldItem::Interface { id, .. } => {
					if let Some(name) = resolve.id_of(*id) {
						interfaces.push(InterfaceName::parse(&name)?);
					}
				}
				WorldItem::Function(_) => funcs.push(resolve.name_world_key(key)),
				WorldItem::Type { .. } => {}
			}
		}
		Ok(())
	};
	split(&mut w.imports.iter(), &mut info.imports, &mut info.import_funcs)?;
	split(&mut w.exports.iter(), &mut info.exports, &mut info.export_funcs)?;
	Ok(info)
}
