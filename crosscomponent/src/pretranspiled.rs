//! Pre-transpiled components: what the crosscomponent-pretranspile crate produces (it
//! includes this file), so that browsers can load a component without the transpiler.
//!
//! The format: `MAGIC`, a `u32` format version, then length-prefixed fields (`u32` little
//! endian lengths): the component's WIT world's name, its WIT encoded as a package, the
//! generated JavaScript, the import keys and the core modules. Lists are a
//! `u32` count followed by their items.

use crate::Error;
use wit_parser::{
	Resolve, WorldId,
	decoding::{DecodedWasm, decode},
};

/// Starts every pre-transpiled component. A component starts with `\0asm` instead.
const MAGIC: &[u8; 4] = b"\0ccj";
/// Bump when the format, the transpile options or `jsfix` change.
const VERSION: u32 = 1;

/// The parts of a pre-transpiled component.
pub(crate) struct Pretranspiled {
	/// The name of the component's world in `wit`.
	pub world: String,
	/// The component's WIT, encoded as a WIT package.
	pub wit: Vec<u8>,
	/// The generated JavaScript module.
	pub source: String,
	/// The import keys the generated code looks up.
	pub imports: Vec<String>,
	/// Core modules by file name.
	pub core: Vec<(String, Vec<u8>)>,
}

/// Whether `bytes` is a pre-transpiled component (rather than a component).
pub(crate) fn is(bytes: &[u8]) -> bool {
	bytes.starts_with(MAGIC)
}

impl Pretranspiled {
	/// Used by crosscomponent-pretranspile.
	#[allow(dead_code)]
	pub fn encode(&self) -> Vec<u8> {
		let mut out = MAGIC.to_vec();
		out.extend(VERSION.to_le_bytes());
		let field = |out: &mut Vec<u8>, b: &[u8]| {
			out.extend((b.len() as u32).to_le_bytes());
			out.extend(b);
		};
		field(&mut out, self.world.as_bytes());
		field(&mut out, &self.wit);
		field(&mut out, self.source.as_bytes());
		out.extend((self.imports.len() as u32).to_le_bytes());
		for i in &self.imports {
			field(&mut out, i.as_bytes());
		}
		out.extend((self.core.len() as u32).to_le_bytes());
		for (name, bytes) in &self.core {
			field(&mut out, name.as_bytes());
			field(&mut out, bytes);
		}
		out
	}

	pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
		let bad = |what: &str| Error::Invalid(format!("pre-transpiled component: {what}"));
		let mut r = Reader(bytes.strip_prefix(MAGIC.as_slice()).ok_or_else(|| bad("missing header"))?);
		let version = r.u32().ok_or_else(|| bad("truncated"))?;
		if version != VERSION {
			return Err(bad(&format!(
				"format {version}, this version of crosscomponent reads format {VERSION}; pretranspile it again"
			)));
		}
		let mut parse = || -> Option<Self> {
			let world = r.string()?;
			let wit = r.bytes()?.to_vec();
			let source = r.string()?;
			let imports = (0..r.u32()?).map(|_| r.string()).collect::<Option<_>>()?;
			let core = (0..r.u32()?).map(|_| Some((r.string()?, r.bytes()?.to_vec()))).collect::<Option<_>>()?;
			Some(Self { world, wit, source, imports, core })
		};
		let p = parse().ok_or_else(|| bad("truncated or malformed"))?;
		if !r.0.is_empty() {
			return Err(bad("trailing bytes"));
		}
		Ok(p)
	}

	/// The component's WIT world.
	pub fn world(&self) -> Result<(Resolve, WorldId), Error> {
		let bad = |what: String| Error::Invalid(format!("pre-transpiled component: {what}"));
		let (resolve, pkg) = match decode(&self.wit).map_err(|e| bad(format!("{e:#}")))? {
			DecodedWasm::WitPackage(resolve, pkg) => (resolve, pkg),
			DecodedWasm::Component(..) => return Err(bad("its WIT is a component".into())),
		};
		let world = *resolve.packages[pkg].worlds.get(&self.world).ok_or_else(|| bad(format!("no world {}", self.world)))?;
		Ok((resolve, world))
	}
}

/// The WIT world of a component or of a pre-transpiled component.
pub(crate) fn world_of(bytes: &[u8]) -> Result<(Resolve, WorldId), Error> {
	if is(bytes) {
		return Pretranspiled::decode(bytes)?.world();
	}
	match decode(bytes).map_err(|e| Error::Invalid(format!("{e:#}")))? {
		DecodedWasm::Component(resolve, world) => Ok((resolve, world)),
		DecodedWasm::WitPackage(..) => Err(Error::Invalid("a WIT package, not a component".into())),
	}
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
	fn u32(&mut self) -> Option<u32> {
		let (n, rest) = self.0.split_first_chunk::<4>()?;
		self.0 = rest;
		Some(u32::from_le_bytes(*n))
	}

	fn bytes(&mut self) -> Option<&'a [u8]> {
		let n = self.u32()? as usize;
		if n > self.0.len() {
			return None;
		}
		let (b, rest) = self.0.split_at(n);
		self.0 = rest;
		Some(b)
	}

	fn string(&mut self) -> Option<String> {
		String::from_utf8(self.bytes()?.to_vec()).ok()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn round_trip_and_rejects() {
		let p = Pretranspiled {
			world: "root".into(),
			wit: vec![1, 2, 3],
			source: "export {}".into(),
			imports: vec!["test:fixtures/log".into()],
			core: vec![("guest.core.wasm".into(), vec![0, 97, 115, 109])],
		};
		let bytes = p.encode();
		assert!(is(&bytes) && !is(b"\0asm\x0d\0\x01\0"));
		let q = Pretranspiled::decode(&bytes).unwrap();
		assert_eq!((q.world, q.wit, q.source, q.imports, q.core), (p.world, p.wit, p.source, p.imports, p.core));
		for n in 0..bytes.len() {
			assert!(Pretranspiled::decode(&bytes[..n]).is_err(), "truncated at {n}");
		}
		let mut extra = bytes.clone();
		extra.push(0);
		assert!(Pretranspiled::decode(&extra).is_err());
		let mut newer = bytes;
		newer[4] = 99;
		assert!(matches!(Pretranspiled::decode(&newer), Err(Error::Invalid(m)) if m.contains("again")));
	}
}
