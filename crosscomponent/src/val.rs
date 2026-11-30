/// A component-model value, as passed to and returned from component and host functions.
///
/// Resources, futures and streams aren't supported yet.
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
}

impl Val {
	/// The field `name` of a record.
	pub fn field(&self, name: &str) -> Option<&Val> {
		match self {
			Val::Record(fields) => fields.iter().find(|(n, _)| n == name).map(|(_, v)| v),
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
