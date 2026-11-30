use crate::Error;
use std::fmt;

/// An interface name, `namespace:package/interface@version`, with an optional version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InterfaceName {
	/// `namespace:package/interface`.
	pub base: String,
	/// `(major, minor, patch)` and any pre-release/build suffix.
	pub version: Option<(u64, u64, u64, String)>,
}

impl InterfaceName {
	pub fn parse(s: &str) -> Result<Self, Error> {
		let (base, version) = match s.split_once('@') {
			Some((b, v)) => (b, Some(parse_version(v).ok_or_else(|| Error::Type(format!("bad version in {s:?}")))?)),
			None => (s, None),
		};
		Ok(Self { base: base.to_string(), version })
	}

	/// Whether an import named `self` can be satisfied by an export named `export`: same
	/// base, and semver-compatible versions (same major, or same minor for `0.x`, or same
	/// patch for `0.0.x`). A missing version on either side matches any version.
	pub fn accepts(&self, export: &InterfaceName) -> bool {
		if self.base != export.base {
			return false;
		}
		match (&self.version, &export.version) {
			(Some(a), Some(b)) => compatible(a, b),
			_ => true,
		}
	}
}

fn compatible(a: &(u64, u64, u64, String), b: &(u64, u64, u64, String)) -> bool {
	if !a.3.is_empty() || !b.3.is_empty() {
		return a == b;
	}
	match (a.0, a.1) {
		(0, 0) => (b.0, b.1, b.2) == (0, 0, a.2),
		(0, minor) => b.0 == 0 && b.1 == minor,
		(major, _) => b.0 == major,
	}
}

fn parse_version(v: &str) -> Option<(u64, u64, u64, String)> {
	let split = v.find(['-', '+']).unwrap_or(v.len());
	let (nums, rest) = v.split_at(split);
	let mut it = nums.split('.').map(|n| n.parse::<u64>().ok());
	let major = it.next()??;
	let minor = it.next().unwrap_or(Some(0))?;
	let patch = it.next().unwrap_or(Some(0))?;
	if it.next().is_some() {
		return None;
	}
	Some((major, minor, patch, rest.to_string()))
}

impl fmt::Display for InterfaceName {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.base)?;
		if let Some((a, b, c, rest)) = &self.version {
			write!(f, "@{a}.{b}.{c}{rest}")?;
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn n(s: &str) -> InterfaceName {
		InterfaceName::parse(s).unwrap()
	}

	#[test]
	fn matching() {
		assert!(n("a:b/c@0.2.0").accepts(&n("a:b/c@0.2.3")));
		assert!(!n("a:b/c@0.2.0").accepts(&n("a:b/c@0.3.0")));
		assert!(n("a:b/c@1.0.0").accepts(&n("a:b/c@1.4.0")));
		assert!(!n("a:b/c@1.0.0").accepts(&n("a:b/c@2.0.0")));
		assert!(!n("a:b/c@0.0.1").accepts(&n("a:b/c@0.0.2")));
		assert!(n("a:b/c").accepts(&n("a:b/c@9.0.0")));
		assert!(!n("a:b/c").accepts(&n("a:b/d")));
		assert_eq!(n("a:b/c@0.2.0-rc.1").to_string(), "a:b/c@0.2.0-rc.1");
	}
}
