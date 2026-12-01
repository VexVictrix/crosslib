//! Native fast path for byte-shaped functions: up to three parameters, each `list<u8>` or
//! `u32`, and no result or one `list<u8>` or `u32`. These are called through wasmtime's
//! typed API, which copies a `list<u8>` straight between a `&[u8]`/`Vec<u8>` and the
//! guest's memory, instead of building a `wasmtime::component::Val` per byte.
//!
//! Every other signature takes the dynamic path. Values that don't match a fast signature
//! are rejected with `Error::Type` before entering the guest.

use super::{Host, Slot, guest_error};
use crate::{ComponentId, Error, HostFunc, Val};
use std::borrow::Cow;
use wasmtime::component::{
	ComponentNamedList, Func, LinkerInstance, Lift, Lower,
	types::{ComponentFunc, Type as WType},
};

/// A type the fast path handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
	/// `u32`
	U,
	/// `list<u8>`
	B,
}

/// A fast signature: parameter kinds and the result's kind, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shape {
	params: Vec<Kind>,
	result: Option<Kind>,
}

fn kind(ty: &WType) -> Option<Kind> {
	match ty {
		WType::U32 => Some(Kind::U),
		WType::List(l) if matches!(l.ty(), WType::U8) => Some(Kind::B),
		_ => None,
	}
}

impl Shape {
	/// The fast signature of `ty`, if it has one.
	pub(super) fn of(ty: &ComponentFunc) -> Option<Shape> {
		let params = ty.params().map(|(_, t)| kind(&t)).collect::<Option<Vec<_>>>()?;
		let mut results = ty.results();
		let result = match (results.next(), results.next()) {
			(None, _) => None,
			(Some(t), None) => Some(kind(&t)?),
			_ => return None,
		};
		(params.len() <= 3).then_some(Shape { params, result })
	}
}

/// An argument checked against its kind.
enum Arg<'a> {
	U(u32),
	B(Cow<'a, [u8]>),
}

fn arg<'a>(k: Kind, v: &'a Val) -> Result<Arg<'a>, Error> {
	match (k, v) {
		(Kind::U, Val::U32(x)) => Ok(Arg::U(*x)),
		(Kind::B, Val::Bytes(b)) => Ok(Arg::B(Cow::Borrowed(b))),
		(Kind::B, Val::List(xs)) => xs
			.iter()
			.map(|x| match x {
				Val::U8(b) => Ok(*b),
				other => Err(Error::Type(format!("expected u8 in list<u8>, got {other:?}"))),
			})
			.collect::<Result<Vec<_>, _>>()
			.map(|b| Arg::B(Cow::Owned(b))),
		(Kind::U, v) => Err(Error::Type(format!("expected u32, got {v:?}"))),
		(Kind::B, v) => Err(Error::Type(format!("expected list<u8>, got {v:?}"))),
	}
}

/// A value the fast path converts: from a checked argument (call parameters), and to and
/// from `Val` (results, host functions). Each type only plays the roles it's used for.
trait Fast<'a>: Sized {
	fn get(a: &'a Arg<'_>) -> Self;
	fn val(self) -> Val;
	fn from(v: Val) -> Result<Self, Error>;
}

impl<'a> Fast<'a> for u32 {
	fn get(a: &'a Arg<'_>) -> Self {
		match a {
			Arg::U(x) => *x,
			Arg::B(_) => unreachable!("checked by `arg`"),
		}
	}
	fn val(self) -> Val {
		Val::U32(self)
	}
	fn from(v: Val) -> Result<Self, Error> {
		match v {
			Val::U32(x) => Ok(x),
			other => Err(Error::Type(format!("expected u32, got {other:?}"))),
		}
	}
}

/// Borrowed bytes: call parameters only.
impl<'a> Fast<'a> for &'a [u8] {
	fn get(a: &'a Arg<'_>) -> Self {
		match a {
			Arg::B(b) => b,
			Arg::U(_) => unreachable!("checked by `arg`"),
		}
	}
	fn val(self) -> Val {
		unreachable!("borrowed bytes are only call parameters")
	}
	fn from(_: Val) -> Result<Self, Error> {
		unreachable!("borrowed bytes are only call parameters")
	}
}

/// Owned bytes: results, and host-function parameters and results.
impl<'a> Fast<'a> for Vec<u8> {
	fn get(_: &'a Arg<'_>) -> Self {
		unreachable!("call parameters are borrowed")
	}
	fn val(self) -> Val {
		Val::Bytes(self)
	}
	fn from(v: Val) -> Result<Self, Error> {
		match arg(Kind::B, &v)? {
			Arg::B(b) => Ok(b.into_owned()),
			Arg::U(_) => unreachable!(),
		}
	}
}

/// Tuples of [`Fast`] values.
trait Tuple<'a>: Sized {
	fn from_args(args: &'a [Arg<'_>]) -> Self;
	fn into_vals(self) -> Vec<Val>;
	fn from_vals(vals: Vec<Val>) -> Result<Self, Error>;
}

macro_rules! tuple {
	($n:literal; $($t:ident $i:tt),*) => {
		#[allow(unused_variables, unused_mut, clippy::unused_unit)]
		impl<'a, $($t: Fast<'a>),*> Tuple<'a> for ($($t,)*) {
			fn from_args(args: &'a [Arg<'_>]) -> Self {
				($($t::get(&args[$i]),)*)
			}
			fn into_vals(self) -> Vec<Val> {
				vec![$(self.$i.val()),*]
			}
			fn from_vals(vals: Vec<Val>) -> Result<Self, Error> {
				if vals.len() != $n {
					return Err(Error::Type(format!("host function returned {} values, expected {}", vals.len(), $n)));
				}
				let mut vals = vals.into_iter();
				Ok(($($t::from(vals.next().unwrap())?,)*))
			}
		}
	};
}

tuple!(0;);
tuple!(1; A 0);
tuple!(2; A 0, B 1);
tuple!(3; A 0, B 1, C 2);

/// Expands `$go!(param types ; result type)` for `$shape`, with `$bt` as the type of
/// `list<u8>` parameters. Every shape `Shape::of` accepts has an arm.
macro_rules! dispatch {
	($shape:expr, $go:ident, $bt:ty) => {
		dispatch!(@arms $shape, $go, $bt;
			[] [U] [B]
			[U U] [U B] [B U] [B B]
			[U U U] [U U B] [U B U] [U B B] [B U U] [B U B] [B B U] [B B B])
	};
	(@arms $shape:expr, $go:ident, $bt:ty; $([$($p:ident)*])*) => {{
		use Kind::{B, U};
		match ($shape.params.as_slice(), $shape.result) {
			$(
				([$($p),*], None) => $go!($(dispatch!(@ty $bt, $p)),* ; ()),
				([$($p),*], Some(U)) => $go!($(dispatch!(@ty $bt, $p)),* ; (u32,)),
				([$($p),*], Some(B)) => $go!($(dispatch!(@ty $bt, $p)),* ; (Vec<u8>,)),
			)*
			_ => unreachable!("not a fast shape: {:?}", $shape),
		}
	}};
	(@ty $bt:ty, U) => { u32 };
	(@ty $bt:ty, B) => { $bt };
}

/// Calls `f`, whose signature is `shape`, through the typed API.
pub(super) fn call(slot: &mut Slot, f: Func, shape: &Shape, args: &[Val]) -> Result<Vec<Val>, Error> {
	let args = shape.params.iter().zip(args).map(|(&k, v)| arg(k, v)).collect::<Result<Vec<_>, _>>()?;
	macro_rules! go {
		($($p:ty),* ; $r:ty) => {
			call_typed::<($($p,)*), $r>(slot, f, &args)
		};
	}
	dispatch!(shape, go, &'_ [u8])
}

fn call_typed<'a, P, R>(slot: &mut Slot, f: Func, args: &'a [Arg<'_>]) -> Result<Vec<Val>, Error>
where
	P: ComponentNamedList + Lower + Tuple<'a>,
	R: ComponentNamedList + Lift + Tuple<'static>,
{
	let typed = f.typed::<P, R>(&slot.store).map_err(|e| Error::Type(e.to_string()))?;
	slot.enter()?;
	let out = typed.call(&mut slot.store, P::from_args(args)).map_err(|e| guest_error(&slot.name, e))?;
	Ok(out.into_vals())
}

/// Defines host function `name` in `li` through the typed API.
pub(super) fn define_host(
	li: &mut LinkerInstance<'_, Host>,
	name: &str,
	shape: &Shape,
	f: HostFunc,
	id: ComponentId,
) -> Result<(), Error> {
	macro_rules! go {
		($($p:ty),* ; $r:ty) => {
			wrap::<($($p,)*), $r>(li, name, f, id)
		};
	}
	dispatch!(shape, go, Vec<u8>)
}

fn wrap<P, R>(li: &mut LinkerInstance<'_, Host>, name: &str, f: HostFunc, id: ComponentId) -> Result<(), Error>
where
	P: ComponentNamedList + Lift + Tuple<'static> + 'static,
	R: ComponentNamedList + Lower + Tuple<'static> + 'static,
{
	li.func_wrap(name, move |mut store, params: P| {
		let out = super::invoke_host(&f, &mut store, id, params.into_vals()).map_err(wasmtime::Error::new)?;
		R::from_vals(out).map_err(wasmtime::Error::new)
	})
	.map_err(|e| Error::Invalid(e.to_string()))
}
