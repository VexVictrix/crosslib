//! The `bindgen!` macro of crosscomponent: reads a WIT world and generates typed Rust over
//! crosscomponent's dynamic `Val` API. Documented on `crosscomponent::bindgen`.

use heck::{ToSnakeCase, ToUpperCamelCase};
use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use std::{collections::BTreeMap, path::PathBuf};
use syn::{
	Ident, LitStr, Token, braced,
	parse::{Parse, ParseStream},
	parse_macro_input,
};
use wit_parser::{
	Docs, Function, FunctionKind, Handle, InterfaceId, Resolve, Type, TypeDefKind, TypeId, TypeOwner, WorldId, WorldItem,
};

#[proc_macro]
pub fn bindgen(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let opts = parse_macro_input!(input as Opts);
	match generate(&opts) {
		Ok(tokens) => tokens.into(),
		Err(e) => syn::Error::new(Span::call_site(), format!("{e:#}")).to_compile_error().into(),
	}
}

/// `{ path: "...", world: "..." }`
struct Opts {
	path: String,
	world: Option<String>,
}

impl Parse for Opts {
	fn parse(input: ParseStream) -> syn::Result<Self> {
		let content;
		braced!(content in input);
		let (mut path, mut world) = (None, None);
		while !content.is_empty() {
			let key: Ident = content.parse()?;
			content.parse::<Token![:]>()?;
			let value: LitStr = content.parse()?;
			match key.to_string().as_str() {
				"path" => path = Some(value.value()),
				"world" => world = Some(value.value()),
				_ => return Err(syn::Error::new(key.span(), "expected `path` or `world`")),
			}
			if content.is_empty() {
				break;
			}
			content.parse::<Token![,]>()?;
		}
		Ok(Opts { path: path.ok_or_else(|| input.error("missing `path`"))?, world })
	}
}

fn generate(opts: &Opts) -> anyhow::Result<TokenStream> {
	let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join(&opts.path);
	let mut resolve = Resolve::default();
	let (pkg, sources) = resolve.push_path(&dir)?;
	let world = resolve.select_world(&[pkg], opts.world.as_deref())?;
	let body = Gen::new(&resolve, world).world();
	// Rebuild when the WIT changes.
	let files = sources.paths().map(|p| p.display().to_string());
	Ok(quote! {
		const _: &[&str] = &[#(include_str!(#files)),*];
		#body
	})
}

/// How borrowed handles are spelled: `&Handle` in parameters of `Exports` methods (at any
/// depth), plain `Handle` elsewhere.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
	Owned,
	Param,
}

struct Gen<'a> {
	r: &'a Resolve,
	world: WorldId,
	imported: Vec<InterfaceId>,
	exported: Vec<InterfaceId>,
}

/// Interface modules sit at `ns::package::interface`, three levels below the call site.
const IFACE_DEPTH: usize = 3;

impl<'a> Gen<'a> {
	fn new(r: &'a Resolve, world: WorldId) -> Self {
		let w = &r.worlds[world];
		let interfaces = |items: &mut dyn Iterator<Item = &WorldItem>, skip_wasi: bool| {
			let mut out = Vec::new();
			for item in items {
				if let WorldItem::Interface { id, .. } = item {
					let wasi = r.id_of(*id).is_some_and(|n| n.starts_with("wasi:"));
					if r.id_of(*id).is_some() && !(skip_wasi && wasi) && !out.contains(id) {
						out.push(*id);
					}
				}
			}
			out
		};
		let imported = interfaces(&mut w.imports.values(), true);
		let exported = interfaces(&mut w.exports.values(), false);
		Gen { r, world, imported, exported }
	}

	fn generated(&self, id: InterfaceId) -> bool {
		self.imported.contains(&id) || self.exported.contains(&id)
	}

	/// `ns`, `package`, `interface` module names of an interface.
	fn iface_path(&self, id: InterfaceId) -> Vec<Ident> {
		let iface = &self.r.interfaces[id];
		let pkg = &self.r.packages[iface.package.expect("interface without a package")].name;
		vec![snake(&pkg.namespace), snake(&pkg.name), snake(iface.name.as_deref().unwrap_or("unnamed"))]
	}

	fn world(&self) -> TokenStream {
		let mut tree: BTreeMap<String, BTreeMap<String, Vec<TokenStream>>> = BTreeMap::new();
		let mut all = self.imported.clone();
		all.extend(self.exported.iter().filter(|id| !self.imported.contains(id)));
		for id in all {
			let path = self.iface_path(id);
			tree.entry(path[0].to_string()).or_default().entry(path[1].to_string()).or_default().push(self.interface(id));
		}
		let modules = tree.into_iter().map(|(ns, pkgs)| {
			let ns = format_ident!("{ns}");
			let pkgs = pkgs.into_iter().map(|(pkg, items)| {
				let pkg = format_ident!("{pkg}");
				quote!(pub mod #pkg { #(#items)* })
			});
			quote!(pub mod #ns { #(#pkgs)* })
		});

		// Types and functions defined in the world itself.
		let w = &self.r.worlds[self.world];
		let types = w.imports.iter().filter_map(|(key, item)| match item {
			WorldItem::Type { id, .. } => Some(self.typedef(*id, &self.r.name_world_key(key), 0)),
			_ => None,
		});
		let funcs: Vec<&Function> = w
			.exports
			.values()
			.filter_map(|item| match item {
				WorldItem::Function(f) => Some(f),
				_ => None,
			})
			.collect();
		let exports = (!funcs.is_empty()).then(|| self.exports(&funcs, 0, quote!("")));
		// Functions imported at the top level: the host's `""` interface.
		let imported: Vec<&Function> = w
			.imports
			.values()
			.filter_map(|item| match item {
				WorldItem::Function(f) => Some(f),
				_ => None,
			})
			.collect();
		let host = (!imported.is_empty()).then(|| self.host_trait(&[], &imported, 0, quote!("")));
		quote! {
			#(#modules)*
			#(#types)*
			#host
			#exports
		}
	}

	fn interface(&self, id: InterfaceId) -> TokenStream {
		let iface = &self.r.interfaces[id];
		let name = self.r.id_of(id).unwrap();
		let module = &self.iface_path(id)[2];
		let docs = docs(&iface.docs);
		let types = iface.types.iter().map(|(n, &tid)| self.typedef(tid, n, IFACE_DEPTH));
		let host = self.imported.contains(&id).then(|| self.host(id));
		let funcs: Vec<&Function> = iface.functions.values().collect();
		let exports = self.exported.contains(&id).then(|| self.exports(&funcs, IFACE_DEPTH, quote!(NAME)));
		quote! {
			#docs
			#[allow(clippy::all, unused_variables, unused_mut)]
			pub mod #module {
				/// The interface's full name.
				pub const NAME: &str = #name;
				#(#types)*
				#host
				#exports
			}
		}
	}

	// ---- Types ----

	fn typedef(&self, id: TypeId, name: &str, depth: usize) -> TokenStream {
		let def = &self.r.types[id];
		let ident = upper(name);
		let docs = docs(&def.docs);
		let tp = quote!(::crosscomponent::typed);
		let val = quote!(::crosscomponent::Val);
		let res = quote!(::core::result::Result<#val, ::crosscomponent::Error>);
		match &def.kind {
			TypeDefKind::Record(rec) => {
				let fid: Vec<Ident> = rec.fields.iter().map(|f| snake(&f.name)).collect();
				let fname: Vec<&str> = rec.fields.iter().map(|f| f.name.as_str()).collect();
				let fty = rec.fields.iter().map(|f| self.ty(&f.ty, depth, Mode::Owned));
				quote! {
					#docs
					#[derive(Clone, Debug, PartialEq)]
					pub struct #ident { #(pub #fid: #fty,)* }
					impl #tp::IntoVal for #ident {
						fn into_val(self, cx: &#tp::Cx) -> #res {
							Ok(#val::Record(::std::vec![#((#fname.to_string(), #tp::IntoVal::into_val(self.#fid, cx)?)),*]))
						}
					}
					impl #tp::FromVal for #ident {
						fn from_val(v: #val) -> ::core::result::Result<Self, ::crosscomponent::Error> {
							let #val::Record(mut fields) = v else { return Err(#tp::mismatch(#name, &v)) };
							Ok(Self { #(#fid: #tp::rt::field(&mut fields, #fname)?,)* })
						}
					}
				}
			}
			TypeDefKind::Variant(var) => {
				let defs = var.cases.iter().map(|c| {
					let case = upper(&c.name);
					let docs = crate::docs(&c.docs);
					match &c.ty {
						Some(t) => {
							let t = self.ty(t, depth, Mode::Owned);
							quote!(#docs #case(#t))
						}
						None => quote!(#docs #case),
					}
				});
				let into = var.cases.iter().map(|c| {
					let (case, n) = (upper(&c.name), &c.name);
					match c.ty {
						Some(_) => quote!(Self::#case(p) => #val::Variant(#n.into(), #tp::IntoVal::into_payload(p, cx)?)),
						None => quote!(Self::#case => #val::Variant(#n.into(), None)),
					}
				});
				let from = var.cases.iter().map(|c| {
					let (case, n) = (upper(&c.name), &c.name);
					match c.ty {
						Some(_) => quote!(#n => Ok(Self::#case(#tp::FromVal::from_payload(payload)?))),
						None => quote!(#n => Ok(Self::#case)),
					}
				});
				quote! {
					#docs
					#[derive(Clone, Debug, PartialEq)]
					pub enum #ident { #(#defs,)* }
					impl #tp::IntoVal for #ident {
						fn into_val(self, cx: &#tp::Cx) -> #res {
							Ok(match self { #(#into,)* })
						}
					}
					impl #tp::FromVal for #ident {
						fn from_val(v: #val) -> ::core::result::Result<Self, ::crosscomponent::Error> {
							match v {
								#val::Variant(case, payload) => match case.as_str() {
									#(#from,)*
									_ => Err(#tp::mismatch(#name, &#val::Variant(case, payload))),
								},
								other => Err(#tp::mismatch(#name, &other)),
							}
						}
					}
				}
			}
			TypeDefKind::Enum(e) => {
				let case: Vec<Ident> = e.cases.iter().map(|c| upper(&c.name)).collect();
				let n: Vec<&str> = e.cases.iter().map(|c| c.name.as_str()).collect();
				let case_docs = e.cases.iter().map(|c| crate::docs(&c.docs));
				quote! {
					#docs
					#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
					pub enum #ident { #(#case_docs #case,)* }
					impl #tp::IntoVal for #ident {
						fn into_val(self, _: &#tp::Cx) -> #res {
							Ok(#val::Enum(match self { #(Self::#case => #n,)* }.to_string()))
						}
					}
					impl #tp::FromVal for #ident {
						fn from_val(v: #val) -> ::core::result::Result<Self, ::crosscomponent::Error> {
							match &v {
								#val::Enum(case) => match case.as_str() {
									#(#n => Ok(Self::#case),)*
									_ => Err(#tp::mismatch(#name, &v)),
								},
								_ => Err(#tp::mismatch(#name, &v)),
							}
						}
					}
				}
			}
			TypeDefKind::Flags(f) => {
				let fid: Vec<Ident> = f.flags.iter().map(|f| snake(&f.name)).collect();
				let n: Vec<&str> = f.flags.iter().map(|f| f.name.as_str()).collect();
				quote! {
					#docs
					#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
					pub struct #ident { #(pub #fid: bool,)* }
					impl #tp::IntoVal for #ident {
						fn into_val(self, _: &#tp::Cx) -> #res {
							let mut set = ::std::vec::Vec::new();
							#(if self.#fid { set.push(#n.to_string()); })*
							Ok(#val::Flags(set))
						}
					}
					impl #tp::FromVal for #ident {
						fn from_val(v: #val) -> ::core::result::Result<Self, ::crosscomponent::Error> {
							let #val::Flags(set) = v else { return Err(#tp::mismatch(#name, &v)) };
							Ok(Self { #(#fid: set.iter().any(|s| s == #n),)* })
						}
					}
				}
			}
			TypeDefKind::Resource if depth == IFACE_DEPTH => {
				let doc = format!(
					"A handle to resource `{name}`. Owned when passed by value, borrowed as `&{ident}`. For a resource the host defines it is the host's `rep` ([`{ident}::new`]); for one a component defines, the host holds it, and it is dropped in its owner with the last clone."
				);
				quote! {
					#docs
					#[doc = #doc]
					#[derive(Clone, Debug, PartialEq, Eq, Hash)]
					pub struct #ident(pub #tp::Handle);
					impl #ident {
						/// A handle to the host's resource `rep`.
						pub fn new(rep: u32) -> Self {
							Self(#tp::Handle::Rep(rep))
						}
						/// The host's `rep`, or the id the runtime gave a component's resource.
						pub fn rep(&self) -> u32 {
							self.0.rep()
						}
					}
					impl #tp::IntoVal for #ident {
						fn into_val(self, cx: &#tp::Cx) -> #res {
							self.0.to_val(cx, NAME, #name, true)
						}
					}
					impl #tp::IntoVal for &#ident {
						fn into_val(self, cx: &#tp::Cx) -> #res {
							self.0.to_val(cx, NAME, #name, false)
						}
					}
					impl #tp::FromVal for #ident {
						fn from_val(v: #val) -> ::core::result::Result<Self, ::crosscomponent::Error> {
							Ok(Self(#tp::FromVal::from_val(v)?))
						}
					}
				}
			}
			TypeDefKind::Type(t) => {
				let t = self.ty(t, depth, Mode::Owned);
				quote!(#docs pub type #ident = #t;)
			}
			TypeDefKind::List(_) | TypeDefKind::Option(_) | TypeDefKind::Result(_) | TypeDefKind::Tuple(_) | TypeDefKind::Handle(_) => {
				let t = self.anonymous(&def.kind, depth, Mode::Owned);
				quote!(#docs pub type #ident = #t;)
			}
			_ => quote!(),
		}
	}

	/// The Rust type for WIT type `t`, written from a module `depth` levels below the call site.
	fn ty(&self, t: &Type, depth: usize, mode: Mode) -> TokenStream {
		match t {
			Type::Bool => quote!(bool),
			Type::U8 => quote!(u8),
			Type::U16 => quote!(u16),
			Type::U32 => quote!(u32),
			Type::U64 => quote!(u64),
			Type::S8 => quote!(i8),
			Type::S16 => quote!(i16),
			Type::S32 => quote!(i32),
			Type::S64 => quote!(i64),
			Type::F32 => quote!(f32),
			Type::F64 => quote!(f64),
			Type::Char => quote!(char),
			Type::String => quote!(::std::string::String),
			Type::ErrorContext => quote!(::core::compile_error!("crosscomponent: error-context isn't supported")),
			Type::Id(id) => self.id_ty(*id, depth, mode),
		}
	}

	fn id_ty(&self, id: TypeId, depth: usize, mode: Mode) -> TokenStream {
		let def = &self.r.types[id];
		if let Some(name) = &def.name {
			let up = supers(depth);
			let n = upper(name);
			match def.owner {
				TypeOwner::Interface(iid) if self.generated(iid) => {
					let path = self.iface_path(iid);
					return quote!(#up #(#path)::* :: #n);
				}
				TypeOwner::World(_) => return quote!(#up #n),
				_ => {
					let msg = format!("crosscomponent: type `{name}` comes from an interface without bindings (WASI?)");
					return quote!(::core::compile_error!(#msg));
				}
			}
		}
		self.anonymous(&def.kind, depth, mode)
	}

	fn anonymous(&self, kind: &TypeDefKind, depth: usize, mode: Mode) -> TokenStream {
		let ty = |t: &Type| self.ty(t, depth, mode);
		let opt = |t: &Option<Type>| t.as_ref().map_or(quote!(()), ty);
		match kind {
			TypeDefKind::List(t) => {
				let t = ty(t);
				quote!(::std::vec::Vec<#t>)
			}
			TypeDefKind::Option(t) => {
				let t = ty(t);
				quote!(::core::option::Option<#t>)
			}
			TypeDefKind::Result(r) => {
				let (ok, err) = (opt(&r.ok), opt(&r.err));
				quote!(::core::result::Result<#ok, #err>)
			}
			TypeDefKind::Tuple(t) => {
				let ts = t.types.iter().map(ty);
				quote!((#(#ts,)*))
			}
			TypeDefKind::Handle(Handle::Own(r)) => self.id_ty(*r, depth, mode),
			TypeDefKind::Handle(Handle::Borrow(r)) => {
				let inner = self.id_ty(*r, depth, mode);
				if mode == Mode::Param { quote!(&#inner) } else { inner }
			}
			TypeDefKind::Type(t) => ty(t),
			other => {
				let msg = format!("crosscomponent: {other:?} isn't supported in bindings yet");
				quote!(::core::compile_error!(#msg))
			}
		}
	}

	/// A host-function parameter: `&Handle` for a top-level `borrow`, the owned type otherwise.
	fn host_param(&self, t: &Type, depth: usize) -> (TokenStream, bool) {
		if let Type::Id(id) = t {
			let def = &self.r.types[*id];
			if let (None, TypeDefKind::Handle(Handle::Borrow(r))) = (&def.name, &def.kind) {
				let inner = self.id_ty(*r, depth, Mode::Owned);
				return (quote!(&#inner), true);
			}
		}
		(self.ty(t, depth, Mode::Owned), false)
	}

	fn resource_name(&self, id: TypeId) -> &str {
		self.r.types[id].name.as_deref().unwrap_or("resource")
	}

	/// `function`, or `entity_new` / `entity_method` / `entity_static` for a resource's
	/// functions. `None` for async functions, which the runtime doesn't support yet.
	fn method_name(&self, f: &Function) -> Option<Ident> {
		let name = match &f.kind {
			FunctionKind::Freestanding => f.name.to_snake_case(),
			FunctionKind::Constructor(t) => format!("{}_new", self.resource_name(*t).to_snake_case()),
			FunctionKind::Method(t) | FunctionKind::Static(t) => {
				format!("{}_{}", self.resource_name(*t).to_snake_case(), f.item_name().to_snake_case())
			}
			_ => return None,
		};
		Some(ident(name))
	}

	// ---- Imported interfaces: a trait for the host to implement ----

	fn host(&self, id: InterfaceId) -> TokenStream {
		let iface = &self.r.interfaces[id];
		let resources = iface
			.types
			.iter()
			.filter(|(_, tid)| matches!(self.r.types[**tid].kind, TypeDefKind::Resource))
			.map(|(n, _)| n.as_str())
			.collect::<Vec<_>>();
		let funcs: Vec<&Function> = iface.functions.values().collect();
		self.host_trait(&resources, &funcs, IFACE_DEPTH, quote!(NAME))
	}

	/// The `Host` trait and `add_to_runtime` for functions (and resources) the host provides
	/// under interface name `name`, generated in a module `depth` levels deep.
	fn host_trait(&self, resources: &[&str], funcs: &[&Function], depth: usize, name: TokenStream) -> TokenStream {
		let tp = quote!(::crosscomponent::typed);
		let mut decls = Vec::new();
		let mut regs = Vec::new();

		for rname in resources {
			let handle = upper(rname);
			let drop = format_ident!("{}_drop", rname.to_snake_case());
			let doc = format!("Called when a component drops a `{rname}` handle it owns, or is unloaded while holding it.");
			decls.push(quote!(#[doc = #doc] fn #drop(&self, handle: #handle);));
			regs.push(quote! {{
				let h = host.clone();
				rt.host_resource(#name, #rname, move |rep| h.#drop(#handle::new(rep)))?;
			}});
		}

		for f in funcs {
			let Some(method) = self.method_name(f) else { continue };
			let mut params = Vec::new();
			let mut lets = Vec::new();
			let mut call = Vec::new();
			for p in &f.params {
				let pid = param_ident(&p.name);
				let (pty, borrowed) = self.host_param(&p.ty, depth);
				params.push(quote!(#pid: #pty));
				let owned = self.ty(&p.ty, depth, Mode::Owned);
				lets.push(quote!(let #pid: #owned = #tp::rt::arg(&mut args)?;));
				call.push(if borrowed { quote!(&#pid) } else { quote!(#pid) });
			}
			let (ret, reply) = match &f.result {
				Some(t) => {
					let t = self.ty(t, depth, Mode::Owned);
					(t, quote!(Ok(::std::vec![#tp::IntoVal::into_val(r, &cx).map_err(|e| e.to_string())?])))
				}
				None => (quote!(()), quote!({ let () = r; Ok(::std::vec::Vec::new()) })),
			};
			let docs = docs(&f.docs);
			let wit_name = &f.name;
			decls.push(quote! {
				#docs
				fn #method(&self, #(#params),*) -> ::core::result::Result<#ret, ::std::string::String>;
			});
			regs.push(quote! {{
				let h = host.clone();
				let cx = rt.typed_cx();
				rt.host_func(#name, #wit_name, move |args: &[::crosscomponent::Val]| {
					let mut args = args.iter().cloned();
					#(#lets)*
					let r = h.#method(#(#call),*)?;
					#reply
				})?;
			}});
		}

		quote! {
			/// This interface, implemented by the host. Register it with [`add_to_runtime`].
			/// Returning `Err` from a function fails the component's call with
			/// `crosscomponent::Error::Host`.
			pub trait Host: Send + Sync + 'static {
				#(#decls)*
			}

			/// Provides this interface, implemented by `host`, to components loaded afterwards.
			pub fn add_to_runtime<H: Host>(
				rt: &mut ::crosscomponent::Runtime,
				host: ::std::sync::Arc<H>,
			) -> ::core::result::Result<(), ::crosscomponent::Error> {
				#(#regs)*
				Ok(())
			}
		}
	}

	// ---- Exported interfaces: typed calls into a component ----

	fn exports(&self, funcs: &[&Function], depth: usize, name: TokenStream) -> TokenStream {
		let tp = quote!(::crosscomponent::typed);
		let methods = funcs.iter().filter_map(|f| Some((f, self.method_name(f)?))).map(|(f, method)| {
			let pid: Vec<Ident> = f.params.iter().map(|p| export_param_ident(&p.name)).collect();
			let pty = f.params.iter().map(|p| self.ty(&p.ty, depth, Mode::Param));
			let (ret, tail) = match &f.result {
				Some(t) => (self.ty(t, depth, Mode::Owned), quote!(#tp::rt::result(out))),
				None => (quote!(()), quote!(#tp::rt::unit(out))),
			};
			let docs = docs(&f.docs);
			let wit_name = &f.name;
			quote! {
				#docs
				pub async fn #method(
					&self,
					rt: &mut ::crosscomponent::Runtime,
					#(#pid: #pty),*
				) -> ::core::result::Result<#ret, ::crosscomponent::Error> {
					let cx = rt.typed_cx();
					let args = ::std::vec![#(#tp::IntoVal::into_val(#pid, &cx)?),*];
					let out = rt.call(self.id, #name, #wit_name, &args).await?;
					#tail
				}
			}
		});
		quote! {
			/// This interface as exported by a loaded component: `Exports::from(id)`.
			#[derive(Clone, Copy, Debug, PartialEq, Eq)]
			pub struct Exports {
				pub id: ::crosscomponent::ComponentId,
			}

			impl ::core::convert::From<::crosscomponent::ComponentId> for Exports {
				fn from(id: ::crosscomponent::ComponentId) -> Self {
					Self { id }
				}
			}

			impl Exports {
				#(#methods)*
			}
		}
	}
}

fn docs(d: &Docs) -> TokenStream {
	match &d.contents {
		Some(c) => quote!(#[doc = #c]),
		None => quote!(),
	}
}

/// `super::super::` for `depth` levels (or `self::` at the call site).
fn supers(depth: usize) -> TokenStream {
	if depth == 0 {
		return quote!(self::);
	}
	let s = (0..depth).map(|_| quote!(super::));
	quote!(#(#s)*)
}

const KEYWORDS: &[&str] = &[
	"as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for",
	"gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self",
	"static", "struct", "super", "trait", "true", "try", "type", "unsafe", "use", "where", "while", "abstract", "become",
	"box", "do", "final", "macro", "override", "priv", "typeof", "unsized", "virtual", "yield",
];

/// An identifier, with `_` appended to Rust keywords.
fn ident(s: String) -> Ident {
	if KEYWORDS.contains(&s.as_str()) { format_ident!("{s}_") } else { format_ident!("{s}") }
}

fn snake(s: &str) -> Ident {
	ident(s.to_snake_case())
}

fn upper(s: &str) -> Ident {
	ident(s.to_upper_camel_case())
}

/// A host-function parameter name (`self` is `this`).
fn param_ident(name: &str) -> Ident {
	if name == "self" { format_ident!("this") } else { snake(name) }
}

/// An `Exports` method parameter name, clear of the method's own `rt` parameter.
fn export_param_ident(name: &str) -> Ident {
	match name.to_snake_case().as_str() {
		"rt" | "cx" | "args" | "out" => format_ident!("{}_", name.to_snake_case()),
		_ => param_ident(name),
	}
}
