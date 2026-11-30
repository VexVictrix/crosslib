/// A component-model value, as passed to and returned from component and host functions.
///
/// Resources defined by the host are [`Val::Resource`]. Resources defined by components,
/// futures and streams can't be values yet.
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
	/// A handle to a resource defined by the host (see [`crate::Runtime::host_resource`]).
	Resource(Resource),
}

/// A resource type defined by the host with [`crate::Runtime::host_resource`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResourceType(pub(crate) u32);

impl ResourceType {
	/// An owned handle to the host's resource `rep`: return it from a constructor or any
	/// host function that gives a component a new resource. When the component drops it,
	/// the type's drop callback is called with `rep`.
	pub fn own(self, rep: u32) -> Val {
		Val::Resource(Resource { ty: self, rep, owned: true })
	}

	/// A borrowed handle to the host's resource `rep`, for passing to a component function
	/// that takes `borrow<T>`.
	pub fn borrow(self, rep: u32) -> Val {
		Val::Resource(Resource { ty: self, rep, owned: false })
	}
}

/// A handle to a host-defined resource: the host's own `rep` (an id or index the host
/// chose), its type, and whether the handle is owned or borrowed.
///
/// An owned handle passed *to* the host (an `own<T>` parameter, or a result of
/// [`crate::Runtime::call`]) belongs to the host from then on: the drop callback is not
/// called for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Resource {
	pub(crate) ty: ResourceType,
	pub(crate) rep: u32,
	pub(crate) owned: bool,
}

impl Resource {
	pub fn ty(self) -> ResourceType {
		self.ty
	}

	pub fn rep(self) -> u32 {
		self.rep
	}

	pub fn is_owned(self) -> bool {
		self.owned
	}

	/// A borrowed handle to the same resource.
	pub fn borrow(self) -> Resource {
		Resource { owned: false, ..self }
	}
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
