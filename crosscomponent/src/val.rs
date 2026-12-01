use std::marker::PhantomData;

/// A component-model value, as passed to and returned from component and host functions.
///
/// Futures and streams can't be values yet.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
	Bool(bool),
	S8(i8),
	U8(u8),
	S16(i16),
	U16(u16),
	S32(i32),
	U32(u32),
	S64(i64),
	U64(u64),
	F32(f32),
	F64(f64),
	Char(char),
	String(String),
	/// A `list<u8>`, kept as bytes rather than one `Val` per element. Lists of `u8` coming
	/// from components and host calls are always `Bytes`. Passing a `list<u8>`, either form
	/// is accepted, but `Bytes` is converted with one copy instead of element by element.
	Bytes(Vec<u8>),
	List(Vec<Val>),
	Record(Vec<(String, Val)>),
	Tuple(Vec<Val>),
	/// Case name and payload.
	Variant(String, Option<Box<Val>>),
	Enum(String),
	Option(Option<Box<Val>>),
	Result(Result<Option<Box<Val>>, Option<Box<Val>>>),
	/// The names of the flags that are set.
	Flags(Vec<String>),
	/// A handle to a resource (see [`Resource`]).
	Resource(Resource),
}

/// A resource type: one defined by the host with [`crate::Runtime::host_resource`], or one
/// defined by a component (see [`Resource`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResourceType(pub(crate) u32);

impl ResourceType {
	/// An owned handle to the host's resource `rep`: return it from a constructor or any
	/// host function that gives a component a new resource. When the component drops it,
	/// the type's drop callback is called with `rep`.
	pub fn own(self, rep: u32) -> Val {
		Val::Resource(Resource { ty: self, rep, owned: true, held: None, _not_send: PhantomData })
	}

	/// A borrowed handle to the host's resource `rep`, for passing to a component function
	/// that takes `borrow<T>`.
	pub fn borrow(self, rep: u32) -> Val {
		Val::Resource(Resource { ty: self, rep, owned: false, held: None, _not_send: PhantomData })
	}
}

/// A handle to a resource.
///
/// - **Defined by the host:** `rep` is the host's own id for it. An owned handle passed
///   *to* the host (an `own<T>` parameter, or a result of [`crate::Runtime::call`])
///   belongs to the host from then on, so the drop callback is not called for it.
/// - **Defined by a component**, received from [`crate::Runtime::call`] or as an `own<T>`
///   parameter of a host function: the host owns it, and `rep` is an id the runtime
///   assigned. Pass it back as `own<T>` (a call argument, or a host function's result) to
///   give it away (later uses fail), or [`borrow`](Self::borrow) it to lend it. It works
///   with the owner and with any component that imports the type. Clones share the one
///   resource, which is dropped in its owner when the last clone is dropped. A
///   `borrow<T>` parameter of a host function is only valid until the function returns.
///
/// Not `Send` on any target, because in the browser it can hold a JavaScript object.
#[derive(Clone)]
pub struct Resource {
	pub(crate) ty: ResourceType,
	pub(crate) rep: u32,
	pub(crate) owned: bool,
	/// The component-defined resource the host holds.
	pub(crate) held: Option<crate::backend::HeldRef>,
	pub(crate) _not_send: PhantomData<*const ()>,
}

impl Resource {
	pub fn ty(&self) -> ResourceType {
		self.ty
	}

	pub fn rep(&self) -> u32 {
		self.rep
	}

	pub fn is_owned(&self) -> bool {
		self.owned
	}

	/// Whether a component defines this resource (rather than the host).
	pub fn is_component_defined(&self) -> bool {
		self.held.is_some()
	}

	/// A borrowed handle to the same resource.
	pub fn borrow(&self) -> Resource {
		Resource { owned: false, ..self.clone() }
	}
}

impl Resource {
	pub(crate) fn host(ty: ResourceType, rep: u32, owned: bool) -> Self {
		Resource { ty, rep, owned, held: None, _not_send: PhantomData }
	}

	/// An owned handle to a component-defined resource the host now holds.
	pub(crate) fn held(ty: ResourceType, held: crate::backend::HeldRef) -> Self {
		Resource { ty, rep: next_held_rep(), owned: true, held: Some(held), _not_send: PhantomData }
	}
}

impl PartialEq for Resource {
	fn eq(&self, other: &Self) -> bool {
		(self.ty, self.rep, self.owned) == (other.ty, other.rep, other.owned)
	}
}

impl Eq for Resource {}

impl std::hash::Hash for Resource {
	fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
		(self.ty, self.rep, self.owned).hash(h);
	}
}

impl std::fmt::Debug for Resource {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let kind = if self.held.is_some() { "component" } else { "host" };
		let own = if self.owned { "own" } else { "borrow" };
		write!(f, "Resource({kind} type {}, rep {}, {own})", self.ty.0, self.rep)
	}
}

/// The `rep` the runtime gives the next component-defined resource the host receives.
pub(crate) fn next_held_rep() -> u32 {
	use std::sync::atomic::{AtomicU32, Ordering};
	static NEXT: AtomicU32 = AtomicU32::new(1);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Val {
	/// The field `name` of a record.
	pub fn field(&self, name: &str) -> Option<&Val> {
		match self {
			Val::Record(fields) => fields.iter().find(|(n, _)| n == name).map(|(_, v)| v),
			_ => None,
		}
	}

	/// The `rep` of a handle to a resource of type `ty`.
	pub fn as_resource(&self, ty: ResourceType) -> Option<u32> {
		match self {
			Val::Resource(r) if r.ty == ty => Some(r.rep),
			_ => None,
		}
	}

	/// The bytes of a `list<u8>`: a [`Val::Bytes`], or `None`.
	pub fn as_bytes(&self) -> Option<&[u8]> {
		match self {
			Val::Bytes(b) => Some(b),
			_ => None,
		}
	}

	pub fn as_str(&self) -> Option<&str> {
		match self {
			Val::String(s) => Some(s),
			_ => None,
		}
	}
}

impl From<&str> for Val {
	fn from(s: &str) -> Self {
		Val::String(s.to_string())
	}
}

impl From<Vec<u8>> for Val {
	fn from(b: Vec<u8>) -> Self {
		Val::Bytes(b)
	}
}

impl From<&[u8]> for Val {
	fn from(b: &[u8]) -> Self {
		Val::Bytes(b.to_vec())
	}
}

impl From<String> for Val {
	fn from(s: String) -> Self {
		Val::String(s)
	}
}

macro_rules! from_prim {
	($($t:ty => $v:ident),*) => {$(
		impl From<$t> for Val {
			fn from(x: $t) -> Self { Val::$v(x) }
		}
	)*};
}
from_prim!(bool => Bool, i8 => S8, u8 => U8, i16 => S16, u16 => U16, i32 => S32, u32 => U32,
	i64 => S64, u64 => U64, f32 => F32, f64 => F64, char => Char);
