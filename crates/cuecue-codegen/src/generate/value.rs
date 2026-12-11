//! What the Rust generator needs from a CUE definition.
//!
//! The generator only talks to [`SchemaValue`]. Today [`super::syntax`] implements it over the
//! syntax tree of a single file; once `cuecue::Value` has introspection (fields with
//! constraints, disjuncts, defaults, bounds, reference paths, docs and attributes) an
//! implementation over evaluated values replaces it, as Go's `cue exp gengotypes` works on
//! `cue.Value`.

/// The shape of a value, one level deep.
#[derive(Debug)]
pub(crate) enum Shape<V> {
    /// A reference to a top-level definition `#name` (`name` without the `#`).
    Ref(String),
    Struct(StructShape<V>),
    /// `{[string]: V}`.
    Map(V),
    /// `[...V]`.
    List(V),
    /// `[A, B]`.
    Tuple(Vec<V>),
    /// `a | *b | c`, with the index of the (single) default.
    Disjunction {
        disjuncts: Vec<V>,
        default: Option<usize>,
    },
    Null,
    Bool,
    String,
    Bytes,
    /// `int` with bounds.
    Int {
        min: Option<i128>,
        max: Option<i128>,
    },
    /// `float32` when `bits32`, otherwise `float`/`float64`.
    Float {
        bits32: bool,
    },
    Number,
    BoolLit(bool),
    StringLit(String),
    /// An integer or float literal, as written.
    NumLit {
        text: String,
        float: bool,
    },
    /// `_`, or something the source cannot describe (the text says what).
    Top(Option<String>),
}

/// A struct literal.
#[derive(Clone, Debug)]
pub(crate) struct StructShape<V> {
    pub(crate) fields: Vec<FieldInfo<V>>,
    /// Embedded values (`#A` in `{#A, b: int}`).
    pub(crate) embeds: Vec<V>,
    /// A `[string]: V` pattern next to the fields (a pattern alone is [`Shape::Map`]).
    pub(crate) pattern: Option<V>,
    /// Has `...`.
    pub(crate) open: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct FieldInfo<V> {
    pub(crate) label: String,
    /// `label?:`.
    pub(crate) optional: bool,
    pub(crate) value: V,
    pub(crate) doc: Option<String>,
    /// The body of a `@rust(...)` attribute.
    pub(crate) rust_attr: Option<String>,
}

pub(crate) trait SchemaValue: Sized + Clone {
    fn shape(&self) -> Shape<Self>;
}
