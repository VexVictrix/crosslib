//! Conversions between Rust types and [`Val`], used by the code [`bindgen!`](crate::bindgen)
//! generates. You can also implement [`IntoVal`] / [`FromVal`] yourself.

use crate::{Error, InterfaceName, Resource, ResourceType, Val};
use std::{
	collections::BTreeMap,
	sync::{Arc, RwLock},
};

/// The host resource types defined so far, by interface and name.
pub(crate) type ResourceMap = Arc<RwLock<BTreeMap<InterfaceName, BTreeMap<String, ResourceType>>>>;

/// What converting into a [`Val`] may need: the host's resource types, so a typed handle
/// can become a [`Val::Resource`]. Get one from [`Runtime::typed_cx`](crate::Runtime::typed_cx).
/// It sees resource types defined after it was created.
#[derive(Clone)]
pub struct Cx {
	pub(crate) resources: ResourceMap,
}

impl Cx {
	/// The host resource type `name` of interface `interface`.
	pub fn resource(&self, interface: &str, name: &str) -> Result<ResourceType, Error> {
		let wanted = InterfaceName::parse(interface)?;
		self.resources
			.read()
			.unwrap()
			.iter()
			.find(|(n, _)| wanted.accepts(n))
			.and_then(|(_, r)| r.get(name).copied())
			.ok_or_else(|| Error::Unsupported(format!("{interface}#{name} is not a resource type defined by the host")))
	}
}

/// What a generated resource handle holds: the host's `rep` for a resource the host
/// defines, or the [`Resource`] for one a component defines.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Handle {
	Rep(u32),
	Resource(Resource),
}

impl Handle {
	/// The host's `rep`, or the id the runtime gave a component's resource.
	pub fn rep(&self) -> u32 {
		match self {
			Handle::Rep(rep) => *rep,
			Handle::Resource(r) => r.rep(),
		}
	}

	/// As an owned or borrowed handle of resource `name` of `interface`.
	#[doc(hidden)]
	pub fn to_val(&self, cx: &Cx, interface: &str, name: &str, owned: bool) -> Result<Val, Error> {
		match self {
			Handle::Rep(rep) => {
				let ty = cx.resource(interface, name)?;
				Ok(if owned { ty.own(*rep) } else { ty.borrow(*rep) })
			}
			Handle::Resource(r) => Ok(Val::Resource(if owned { r.clone() } else { r.borrow() })),
		}
	}
}

impl FromVal for Handle {
	fn from_val(v: Val) -> Result<Self, Error> {
		match v {
			Val::Resource(r) if r.is_component_defined() => Ok(Handle::Resource(r)),
			Val::Resource(r) => Ok(Handle::Rep(r.rep())),
			other => Err(mismatch("resource handle", &other)),
		}
	}
}

/// A Rust value that can be passed to a component.
pub trait IntoVal {
	fn into_val(self, cx: &Cx) -> Result<Val, Error>;

	/// A `Vec` of these as a list: one `Val` per element, except `u8` ([`Val::Bytes`]).
	#[doc(hidden)]
	fn list_into_val(xs: Vec<Self>, cx: &Cx) -> Result<Val, Error>
	where
		Self: Sized,
	{
		Ok(Val::List(xs.into_iter().map(|x| x.into_val(cx)).collect::<Result<_, _>>()?))
	}

	/// As the payload of a variant, `option` or `result`: `None` for `()`.
	#[doc(hidden)]
	fn into_payload(self, cx: &Cx) -> Result<Option<Box<Val>>, Error>
	where
		Self: Sized,
	{
		Ok(Some(Box::new(self.into_val(cx)?)))
	}
}

/// A Rust value that can be received from a component.
pub trait FromVal: Sized {
	fn from_val(v: Val) -> Result<Self, Error>;

	/// A list of these: from [`Val::List`], and for `u8` also [`Val::Bytes`].
	#[doc(hidden)]
	fn list_from_val(v: Val) -> Result<Vec<Self>, Error> {
		match v {
			Val::List(xs) => xs.into_iter().map(Self::from_val).collect(),
			other => Err(mismatch("list", &other)),
		}
	}

	/// From the payload of a variant, `option` or `result`: `()` accepts `None`.
	#[doc(hidden)]
	fn from_payload(v: Option<Box<Val>>) -> Result<Self, Error> {
		match v {
			Some(v) => Self::from_val(*v),
			None => Err(Error::Type("missing payload".into())),
		}
	}
}

/// A type mismatch: expected `what`, got `v`.
pub fn mismatch(what: &str, v: &Val) -> Error {
	Error::Type(format!("expected {what}, got {v:?}"))
}

macro_rules! prim {
	($($t:ty => $v:ident),*) => {$(
		impl IntoVal for $t {
			fn into_val(self, _: &Cx) -> Result<Val, Error> {
				Ok(Val::$v(self))
			}
		}
		impl FromVal for $t {
			fn from_val(v: Val) -> Result<Self, Error> {
				match v {
					Val::$v(x) => Ok(x),
					other => Err(mismatch(stringify!($t), &other)),
				}
			}
		}
	)*};
}
prim!(bool => Bool, i8 => S8, i16 => S16, u16 => U16, i32 => S32, u32 => U32,
	i64 => S64, u64 => U64, f32 => F32, f64 => F64, char => Char, String => String);

impl IntoVal for u8 {
	fn into_val(self, _: &Cx) -> Result<Val, Error> {
		Ok(Val::U8(self))
	}

	fn list_into_val(xs: Vec<u8>, _: &Cx) -> Result<Val, Error> {
		Ok(Val::Bytes(xs))
	}
}

impl FromVal for u8 {
	fn from_val(v: Val) -> Result<Self, Error> {
		match v {
			Val::U8(x) => Ok(x),
			other => Err(mismatch("u8", &other)),
		}
	}

	fn list_from_val(v: Val) -> Result<Vec<u8>, Error> {
		match v {
			Val::Bytes(b) => Ok(b),
			Val::List(xs) => xs.into_iter().map(u8::from_val).collect(),
			other => Err(mismatch("list<u8>", &other)),
		}
	}
}

impl IntoVal for &str {
	fn into_val(self, _: &Cx) -> Result<Val, Error> {
		Ok(Val::String(self.to_string()))
	}
}

impl IntoVal for () {
	fn into_val(self, _: &Cx) -> Result<Val, Error> {
		Ok(Val::Tuple(Vec::new()))
	}

	fn into_payload(self, _: &Cx) -> Result<Option<Box<Val>>, Error> {
		Ok(None)
	}
}

impl FromVal for () {
	fn from_val(v: Val) -> Result<Self, Error> {
		match v {
			Val::Tuple(xs) if xs.is_empty() => Ok(()),
			other => Err(mismatch("()", &other)),
		}
	}

	fn from_payload(v: Option<Box<Val>>) -> Result<Self, Error> {
		match v {
			None => Ok(()),
			Some(v) => Self::from_val(*v),
		}
	}
}

impl<T: IntoVal> IntoVal for Vec<T> {
	fn into_val(self, cx: &Cx) -> Result<Val, Error> {
		T::list_into_val(self, cx)
	}
}

impl<T: FromVal> FromVal for Vec<T> {
	fn from_val(v: Val) -> Result<Self, Error> {
		T::list_from_val(v)
	}
}

impl<T: IntoVal> IntoVal for Option<T> {
	fn into_val(self, cx: &Cx) -> Result<Val, Error> {
		Ok(Val::Option(self.map(|x| x.into_val(cx).map(Box::new)).transpose()?))
	}
}

impl<T: FromVal> FromVal for Option<T> {
	fn from_val(v: Val) -> Result<Self, Error> {
		match v {
			Val::Option(x) => x.map(|x| T::from_val(*x)).transpose(),
			other => Err(mismatch("option", &other)),
		}
	}
}

impl<T: IntoVal, E: IntoVal> IntoVal for Result<T, E> {
	fn into_val(self, cx: &Cx) -> Result<Val, Error> {
		Ok(Val::Result(match self {
			Ok(x) => Ok(x.into_payload(cx)?),
			Err(e) => Err(e.into_payload(cx)?),
		}))
	}
}

impl<T: FromVal, E: FromVal> FromVal for Result<T, E> {
	fn from_val(v: Val) -> Result<Self, Error> {
		match v {
			Val::Result(Ok(x)) => Ok(Ok(T::from_payload(x)?)),
			Val::Result(Err(e)) => Ok(Err(E::from_payload(e)?)),
			other => Err(mismatch("result", &other)),
		}
	}
}

macro_rules! tuple {
	($($n:tt $t:ident),+) => {
		impl<$($t: IntoVal),+> IntoVal for ($($t,)+) {
			fn into_val(self, cx: &Cx) -> Result<Val, Error> {
				Ok(Val::Tuple(vec![$(self.$n.into_val(cx)?),+]))
			}
		}
		impl<$($t: FromVal),+> FromVal for ($($t,)+) {
			fn from_val(v: Val) -> Result<Self, Error> {
				let Val::Tuple(xs) = v else { return Err(mismatch("tuple", &v)) };
				let mut xs = xs.into_iter();
				let out = ($($t::from_val(xs.next().ok_or_else(|| Error::Type(format!("tuple is missing element {}", $n)))?)?,)+);
				match xs.next() {
					None => Ok(out),
					Some(_) => Err(Error::Type("tuple has too many elements".into())),
				}
			}
		}
	};
}
tuple!(0 A);
tuple!(0 A, 1 B);
tuple!(0 A, 1 B, 2 C);
tuple!(0 A, 1 B, 2 C, 3 D);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F, 6 G);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F, 6 G, 7 H);

/// Helpers for generated code.
#[doc(hidden)]
pub mod rt {
	use super::*;

	/// Takes and converts the next argument of a host function.
	pub fn arg<T: FromVal>(args: &mut impl Iterator<Item = Val>) -> Result<T, String> {
		let v = args.next().ok_or("missing argument")?;
		T::from_val(v).map_err(|e| e.to_string())
	}

	/// Takes field `name` out of a record's fields.
	pub fn field<T: FromVal>(fields: &mut Vec<(String, Val)>, name: &str) -> Result<T, Error> {
		let i = fields
			.iter()
			.position(|(n, _)| n == name)
			.ok_or_else(|| Error::Type(format!("record is missing field {name}")))?;
		T::from_val(fields.swap_remove(i).1)
	}

	/// The single result of a component function.
	pub fn result<T: FromVal>(out: Vec<Val>) -> Result<T, Error> {
		let mut out = out.into_iter();
		match (out.next(), out.next()) {
			(Some(v), None) => T::from_val(v),
			_ => Err(Error::Type("expected one result".into())),
		}
	}

	/// A component function without results.
	pub fn unit(out: Vec<Val>) -> Result<(), Error> {
		if out.is_empty() { Ok(()) } else { Err(Error::Type("expected no results".into())) }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn cx() -> Cx {
		Cx { resources: ResourceMap::default() }
	}

	#[test]
	fn round_trips() {
		let v = (1u32, Some("x".to_string()), vec![Ok::<i64, ()>(-3), Err(())]).into_val(&cx()).unwrap();
		assert_eq!(
			v,
			Val::Tuple(vec![
				Val::U32(1),
				Val::Option(Some(Box::new(Val::from("x")))),
				Val::List(vec![Val::Result(Ok(Some(Box::new(Val::S64(-3))))), Val::Result(Err(None))]),
			])
		);
		let back: (u32, Option<String>, Vec<Result<i64, ()>>) = FromVal::from_val(v).unwrap();
		assert_eq!(back, (1, Some("x".into()), vec![Ok(-3), Err(())]));
		assert!(u32::from_val(Val::S32(1)).is_err());
		assert!(cx().resource("a:b/c", "d").is_err());
	}
}
