//! What the Rust generator needs from a CUE value: its [`Shape`], one level deep.
//! [`super::eval`] reads it from evaluated values, as `cue exp gengotypes` reads `cue.Value`.

/// The shape of a value, one level deep.
#[derive(Debug)]
pub(crate) enum Shape<V> {
    /// A reference to a definition, by generated type name (`#A.#B` → `A_B`).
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
    /// An integer or float literal.
    NumLit {
        text: String,
        float: bool,
    },
    /// `_`, or a value with no Rust type (the text says which kinds).
    Top(Option<String>),
}

/// A struct literal.
#[derive(Clone, Debug)]
pub(crate) struct StructShape<V> {
    pub(crate) fields: Vec<FieldInfo<V>>,
    /// A `[string]: V` pattern next to the fields (a pattern alone is [`Shape::Map`]).
    pub(crate) pattern: Option<V>,
    /// Not closed.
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
