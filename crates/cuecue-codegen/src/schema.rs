//! CUE schemas from Rust types: the [`CueSchema`] trait, its impls for std types, and
//! [`schema`], which prints every definition a type needs as one formatted CUE file.
//!
//! Integers map to CUE's predeclared bounded types (`int32`, `uint8`, ...), as `cue get go`
//! does for Go's sized integers.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;

pub use cuecue_format::FormatError;

/// A Rust type with a CUE schema. Derive it with `#[derive(CueSchema)]`.
///
/// Named types (derived structs and enums) register a definition `#Name` in the
/// [`Definitions`] and return a reference to it; other types return an inline expression.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no CUE schema",
    note = "derive `CueSchema` for it, or give the field `#[cue(type = \"...\")]`"
)]
pub trait CueSchema {
    /// The CUE expression for `Self`, e.g. `int32`, `[...string]` or `#User`.
    fn cue_type(defs: &mut Definitions) -> String;

    /// `Some(inner)` for `Option<T>`: a field of this type is optional and nullable.
    #[doc(hidden)]
    fn __cue_option(defs: &mut Definitions) -> Option<String> {
        let _ = defs;
        None
    }

    /// `Some(value)` for string-keyed maps: a `#[serde(flatten)]` field of this type becomes a
    /// pattern constraint over the other fields.
    #[doc(hidden)]
    fn __cue_map_value(defs: &mut Definitions) -> Option<String> {
        let _ = defs;
        None
    }
}

/// The definitions collected while generating a schema, in first-use order.
///
/// Definitions are keyed by the Rust type's full path ([`std::any::type_name`]), so types
/// with the same name in different modules get separate definitions. Their CUE names are
/// chosen in first-use order: the first type named `User` is `#User`; a later, different
/// type named `User` is prefixed with its module path, one segment at a time from the
/// innermost, until the name is free (`a::b::User` → `#b_User`, then `#a_b_User`), and
/// numbered as a last resort (`#User_2`, `#User_3`, ...).
#[derive(Debug, Default)]
pub struct Definitions {
    defs: Vec<Def>,
}

#[derive(Debug)]
struct Def {
    /// The Rust type's full path.
    key: String,
    /// The CUE definition name, without `#`.
    name: String,
    doc: String,
    /// `None` while it is being generated (recursion).
    body: Option<String>,
}

impl Definitions {
    /// Registers the definition of the Rust type `key` (its full path, from
    /// [`std::any::type_name`]) under `name`, or under a module-qualified name if another
    /// type already holds `name` (see [`Definitions`]), and returns the reference (`#name`).
    /// A type is registered once; recursive uses see the reference. `doc` is printed as `//`
    /// comments above the definition.
    pub fn define(
        &mut self,
        key: &str,
        name: String,
        doc: &str,
        body: impl FnOnce(&mut Definitions) -> String,
    ) -> String {
        if let Some(d) = self.defs.iter().find(|d| d.key == key) {
            return format!("#{}", d.name);
        }
        let name = self.free_name(key, name);
        let r = format!("#{name}");
        let i = self.defs.len();
        self.defs.push(Def {
            key: key.to_owned(),
            name,
            doc: doc.to_owned(),
            body: None,
        });
        let b = body(self);
        self.defs[i].body = Some(b);
        r
    }

    /// `name`, or the first free module-qualified or numbered variant of it.
    fn free_name(&self, key: &str, name: String) -> String {
        let taken = |n: &str| self.defs.iter().any(|d| d.name == n);
        if !taken(&name) {
            return name;
        }
        // The module path: the type path before its generic arguments, without the type.
        let path = key.split('<').next().unwrap_or(key);
        let mut modules: Vec<String> = path
            .split("::")
            .map(|m| {
                m.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect()
            })
            .filter(|m: &String| !m.is_empty())
            .collect();
        modules.pop();
        let mut qualified = name.clone();
        for m in modules.iter().rev() {
            qualified = format!("{m}_{qualified}");
            if !taken(&qualified) {
                return qualified;
            }
        }
        // Of these `len + 1` candidates at most `len` are taken, so one is free.
        (2..=self.defs.len() + 2)
            .map(|i| format!("{name}_{i}"))
            .find(|n| !taken(n))
            .unwrap_or(name)
    }

    /// `ty` as declarations to embed in a struct: a definition's fields are spelled out,
    /// because CUE does not allow adding fields next to an embedded closed definition.
    #[doc(hidden)]
    pub fn __embed(&self, ty: &str) -> String {
        let body = ty
            .strip_prefix('#')
            .and_then(|n| self.defs.iter().find(|d| d.name == n))
            .and_then(|d| d.body.as_deref())
            .and_then(|b| b.strip_prefix("{\n"));
        match body {
            Some(b) => b
                .strip_suffix("...\n}")
                .or_else(|| b.strip_suffix('}'))
                .unwrap_or(b)
                .to_owned(),
            None => format!("{ty}\n"),
        }
    }

    /// The definitions as (unformatted) CUE source.
    pub fn to_cue(&self) -> String {
        let mut s = String::new();
        for d in &self.defs {
            for l in d.doc.lines() {
                let _ = writeln!(s, "//{l}");
            }
            let _ = writeln!(s, "#{}: {}\n", d.name, d.body.as_deref().unwrap_or("_"));
        }
        s
    }
}

/// The formatted CUE schema of `T`: every definition it needs, `T`'s own first.
///
/// # Errors
/// [`FormatError`] if a `#[cue(...)]` expression made the output invalid CUE.
pub fn schema<T: CueSchema + ?Sized>() -> Result<String, FormatError> {
    let mut defs = Definitions::default();
    T::cue_type(&mut defs);
    cuecue_format::format_source(&defs.to_cue(), &cuecue_format::FormatOptions::default())
}

/// Build the CUE constraint for a Rust type in an existing evaluation context.
/// Like Go's `Context.EncodeType`, this needs no sample value. Named definitions
/// share a scope, including recursive references. Inline types retain their root
/// expression even when the schema needs no definitions.
///
/// ```
/// use cuecue::Context;
/// use cuecue_codegen::encode_type;
///
/// let mut ctx = Context::new();
/// let ports = encode_type::<Vec<u16>>(&mut ctx)?;
/// let data = ctx.encode(&[80, 65536])?;
/// let checked = ctx.unify(&[ports, data]);
/// assert!(ctx.validate(checked, true).is_err());
/// # Ok::<(),cuecue::Error>(())
/// ```
///
/// # Errors
/// Returns the compiler diagnostics for invalid definitions or type expressions.
#[cfg(feature = "generate")]
pub fn encode_type<T: CueSchema + ?Sized>(
    ctx: &mut cuecue::Context,
) -> Result<cuecue::Value, cuecue::Error> {
    use cuecue::{CompileOptions, syntax};
    let mut defs = Definitions::default();
    let expr = T::cue_type(&mut defs);
    let name = std::any::type_name::<T>();
    let scope = if defs.defs.is_empty() {
        None
    } else {
        Some(ctx.compile_str_with(name, &defs.to_cue(), CompileOptions::default())?)
    };
    let parsed = syntax::parse_expr(&expr, syntax::FileId(0));
    ctx.build_expr(
        name,
        &expr,
        parsed,
        CompileOptions {
            scope,
            ..CompileOptions::default()
        },
    )
}

/// A CUE-safe name fragment for a generic argument's type expression (`[...#User]` → `ListUser`).
#[doc(hidden)]
pub fn __mangle(ty: &str) -> String {
    let ty = ty.replace("[...", "List").replace("[string]:", "Map");
    ty.chars().filter(char::is_ascii_alphanumeric).collect()
}

/// The JSON (hence CUE) text of a serde default; `None` when it cannot be serialized or is `null`.
#[doc(hidden)]
pub fn __default_json<T: serde::Serialize + ?Sized>(v: &T) -> Option<String> {
    serde_json::to_string(v).ok().filter(|s| s != "null")
}

macro_rules! leaf {
    ($($t:ty => $e:expr),* $(,)?) => {$(
        impl CueSchema for $t {
            fn cue_type(_: &mut Definitions) -> String { $e.to_owned() }
        }
    )*};
}

leaf! {
    bool => "bool", str => "string", String => "string",
    char => r#"string & =~"^(?s:.)$""#,
    i8 => "int8", i16 => "int16", i32 => "int32", i64 => "int64", i128 => "int128",
    isize => "int64",
    u8 => "uint8", u16 => "uint16", u32 => "uint32", u64 => "uint64", u128 => "uint128",
    usize => "uint64",
    f32 => "float32", f64 => "float64",
    () => "null",
    serde_json::Value => "_",
}

impl<T: ?Sized> CueSchema for std::marker::PhantomData<T> {
    fn cue_type(_: &mut Definitions) -> String {
        "null".to_owned()
    }
}

macro_rules! wrapper {
    ($($t:ident),*) => {$(
        impl<T: CueSchema + ?Sized> CueSchema for $t<T> {
            fn cue_type(defs: &mut Definitions) -> String { T::cue_type(defs) }
            fn __cue_option(defs: &mut Definitions) -> Option<String> { T::__cue_option(defs) }
            fn __cue_map_value(defs: &mut Definitions) -> Option<String> { T::__cue_map_value(defs) }
        }
    )*};
}
wrapper!(Box, Rc, Arc);

impl<T: CueSchema + ?Sized> CueSchema for &T {
    fn cue_type(defs: &mut Definitions) -> String {
        T::cue_type(defs)
    }
}

impl<T: CueSchema + ?Sized> CueSchema for &mut T {
    fn cue_type(defs: &mut Definitions) -> String {
        T::cue_type(defs)
    }
}

impl<T: CueSchema + ToOwned + ?Sized> CueSchema for Cow<'_, T> {
    fn cue_type(defs: &mut Definitions) -> String {
        T::cue_type(defs)
    }
}

impl<T: CueSchema> CueSchema for Option<T> {
    fn cue_type(defs: &mut Definitions) -> String {
        format!("null | {}", T::cue_type(defs))
    }
    fn __cue_option(defs: &mut Definitions) -> Option<String> {
        Some(T::cue_type(defs))
    }
}

macro_rules! list {
    ($($t:ident),*) => {$(
        impl<T: CueSchema> CueSchema for $t<T> {
            fn cue_type(defs: &mut Definitions) -> String { format!("[...{}]", T::cue_type(defs)) }
        }
    )*};
}
list!(Vec, VecDeque, BTreeSet);

impl<T: CueSchema, S> CueSchema for HashSet<T, S> {
    fn cue_type(defs: &mut Definitions) -> String {
        format!("[...{}]", T::cue_type(defs))
    }
}

impl<T: CueSchema> CueSchema for [T] {
    fn cue_type(defs: &mut Definitions) -> String {
        format!("[...{}]", T::cue_type(defs))
    }
}

impl<T: CueSchema, const N: usize> CueSchema for [T; N] {
    // ponytail: spells out N elements; switch to `list.Repeat` if huge arrays show up.
    fn cue_type(defs: &mut Definitions) -> String {
        let t = T::cue_type(defs);
        format!("[{}]", vec![t; N].join(", "))
    }
}

impl<K, V: CueSchema, S> CueSchema for HashMap<K, V, S> {
    fn cue_type(defs: &mut Definitions) -> String {
        format!("{{[string]: {}}}", V::cue_type(defs))
    }
    fn __cue_map_value(defs: &mut Definitions) -> Option<String> {
        Some(V::cue_type(defs))
    }
}

impl<K, V: CueSchema> CueSchema for BTreeMap<K, V> {
    fn cue_type(defs: &mut Definitions) -> String {
        format!("{{[string]: {}}}", V::cue_type(defs))
    }
    fn __cue_map_value(defs: &mut Definitions) -> Option<String> {
        Some(V::cue_type(defs))
    }
}

macro_rules! tuple {
    ($($n:ident)+) => {
        impl<$($n: CueSchema),+> CueSchema for ($($n,)+) {
            fn cue_type(defs: &mut Definitions) -> String {
                let v: Vec<String> = vec![$($n::cue_type(defs)),+];
                format!("[{}]", v.join(", "))
            }
        }
    };
}
tuple!(A);
tuple!(A B);
tuple!(A B C);
tuple!(A B C D);
tuple!(A B C D E);
tuple!(A B C D E F);
tuple!(A B C D E F G);
tuple!(A B C D E F G H);
tuple!(A B C D E F G H I);
tuple!(A B C D E F G H I J);
tuple!(A B C D E F G H I J K);
tuple!(A B C D E F G H I J K L);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves() {
        let mut d = Definitions::default();
        assert_eq!(Option::<Vec<u8>>::cue_type(&mut d), "null | [...uint8]");
        assert_eq!(
            HashMap::<String, Box<i16>>::cue_type(&mut d),
            "{[string]: int16}"
        );
        assert_eq!(<(i32, String)>::cue_type(&mut d), "[int32, string]");
        assert_eq!(<[bool; 2]>::cue_type(&mut d), "[bool, bool]");
        assert_eq!(__mangle("[...#User]"), "ListUser");
    }
}
