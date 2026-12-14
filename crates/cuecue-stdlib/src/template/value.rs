//! Template data and the Go values the executor moves around.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use dashu_int::IBig;

/// Template data: a CUE value decoded the way `cue.Value.Decode` fills an `interface{}`.
///
/// Structs become `Map` (Go `map[string]interface{}`; keys are always iterated sorted), lists
/// `List`, integers that fit in 64 bits `Int` (Go `int64`) and others `BigInt` (`*big.Int`),
/// floats `Float` (`float64`), bytes `Bytes` (`[]byte`) and `null` `Null` (a nil interface).
#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    Null,
    Bool(bool),
    GoInt(i64),
    Int(i64),
    BigInt(IBig),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    List(Vec<Data>),
    Map(BTreeMap<String, Data>),
    /// Go struct fields preserve their declared type and distinguish nil from empty.
    Slice(&'static str, Option<Vec<Data>>),
    TypedMap(&'static str, Option<BTreeMap<String, Data>>),
    NamedString(&'static str, String),
    Object(std::sync::Arc<Object>),
}

/// A defined integer type retains its methods on values yielded by range.
#[derive(Debug)]
pub(crate) struct NamedInteger {
    value: i64,
    pub(crate) make: fn(i64) -> Data,
}

/// A typed receiver. Fields are stored in declaration order, as in Go's fmt.
#[derive(Debug)]
pub struct Object {
    pub name: &'static str,
    /// Declared interface types of fields and method results, for reflection.
    pub interfaces: &'static [(&'static str, &'static str)],
    /// Underlying values for a named slice with methods.
    pub elements: Option<Vec<Data>>,
    pub fields: Vec<(&'static str, Data)>,
    pub methods: Vec<(&'static str, Method)>,
    pub display: Option<String>,
    pub(crate) render: Option<fn(&Arc<Object>) -> String>,
    pub nil: bool,
    pub(crate) integer: Option<NamedInteger>,
}

impl PartialEq for Object {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
            || (!self.name.starts_with('*')
                && self.name == other.name
                && self.nil == other.nil
                && self.integer_value() == other.integer_value()
                && self.fields == other.fields)
    }
}

impl Object {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            fields: Vec::new(),
            interfaces: &[],
            elements: None,
            methods: Vec::new(),
            display: None,
            render: None,
            nil: false,
            integer: None,
        }
    }

    /// Define an integer receiver and its constructor for range iteration.
    pub fn named_integer(name: &'static str, value: i64, make: fn(i64) -> Data) -> Self {
        Self {
            integer: Some(NamedInteger { value, make }),
            ..Self::new(name)
        }
    }

    pub fn integer_value(&self) -> Option<i64> {
        self.integer.as_ref().map(|n| n.value)
    }

    /// A receiver whose String method depends on mutable state.
    pub fn dynamic_display(&mut self, render: fn(&Arc<Object>) -> String) {
        self.render = Some(render);
    }

    /// Bind state shared by multiple methods of a single receiver.
    pub fn bind(
        &mut self,
        name: &'static str,
        params: &'static [Parameter],
        f: impl Fn(&Arc<Object>, &[Argument<'_>]) -> Result<Data, String> + Send + Sync + 'static,
    ) {
        self.methods
            .push((name, Method::Bound(params, Box::new(f))));
    }

    pub fn field(&self, name: &str) -> Option<&Data> {
        self.fields.iter().find(|(k, _)| *k == name).map(|(_, v)| v)
    }
}

impl From<Object> for Data {
    fn from(value: Object) -> Self {
        Self::Object(value.into())
    }
}

/// Arguments passed to a method after template type checking.
#[derive(Debug)]
pub enum Argument<'a> {
    Slice(Vec<Data>),
    Bytes(Vec<u8>),
    Other(&'static str),
    Int(i64),
    Object(&'a Arc<Object>),
    String(String),
    Nil,
    Bool(bool),
}

type Callback = fn(&Object, &[Argument<'_>]) -> Result<Data, String>;

/// A named integer accepts integer constants. Function parameters accept nil.
#[derive(Clone, Copy, Debug)]
pub enum Parameter {
    Type(&'static str),
    NamedInt(&'static str),
    Func(&'static str),
}

type Bound = dyn Fn(&Arc<Object>, &[Argument<'_>]) -> Result<Data, String> + Send + Sync;

/// A method exposed by a template receiver.
pub enum Method {
    Getter(Data),
    Call(&'static [Parameter], Callback),
    Bound(&'static [Parameter], Box<Bound>),
    /// Go rejects a signature with unsupported results before calling it.
    Invalid(usize, &'static str),
    /// Index in the execution's reference table, for cyclic object graphs.
    Reference(usize),
}

impl std::fmt::Debug for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Getter(d) => f.debug_tuple("Getter").field(d).finish(),
            Self::Reference(i) => f.debug_tuple("Reference").field(i).finish(),
            Self::Invalid(n, s) => f.debug_tuple("Invalid").field(n).field(s).finish(),
            Self::Call(p, _) | Self::Bound(p, _) => f.debug_tuple("Call").field(p).finish(),
        }
    }
}

/// A non-nil Go value of one of the types a template can see.
#[derive(Debug, Clone)]
pub(crate) enum Go<'a> {
    Stringer(usize, &'a super::StringArg<'a>),
    Reference(&'static str, &'a (dyn std::fmt::Debug + Sync), usize, usize),
    Bool(bool),
    /// Go `int`: template constants and `len`.
    Int(i64),
    /// Go `int64`: integer data.
    Int64(i64),
    /// Go `uint8`: `index` of a string or byte slice.
    Uint8(u8),
    Float(f64),
    Complex(f64, f64),
    Str(Cow<'a, [u8]>, &'static str),
    Bytes(Bytes<'a>),
    List(List<'a>),
    Map(&'a BTreeMap<String, Data>, &'static str, bool),
    Big(&'a IBig),
    Object(&'a Arc<Object>),
}

/// A `[]uint8` from `bytes.Clone` of the data: `len` bytes from `start` of a backing array of
/// capacity `start + cap`, whose bytes past the data are zero (`buf` is padded once a slice
/// reaches them).
#[derive(Debug, Clone)]
pub(crate) struct Bytes<'a> {
    buf: Cow<'a, [u8]>,
    start: usize,
    len: usize,
    cap: usize,
}

impl<'a> Bytes<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            buf: Cow::Borrowed(data),
            start: 0,
            len: data.len(),
            cap: bytes_clone_cap(data.len()),
        }
    }

    /// `reflect.Value.Cap`.
    pub(crate) fn cap(&self) -> usize {
        self.cap
    }

    /// `reflect.Value.Slice3(i, j, k)` (`k` is the capacity for `Slice`); the caller checks
    /// `i <= j <= k <= cap`.
    pub(crate) fn slice(mut self, i: usize, j: usize, k: usize) -> Self {
        if self.start + j > self.buf.len() {
            self.buf.to_mut().resize(self.start + self.cap, 0);
        }
        Self {
            buf: self.buf,
            start: self.start + i,
            len: j - i,
            cap: k - i,
        }
    }
}

impl std::ops::Deref for Bytes<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.buf[self.start..self.start + self.len]
    }
}

/// A `[]interface{}` as `cue.Value.Decode` builds it: `len` elements from `start` of a backing
/// array of capacity `start + cap`, whose elements past the data are nil.
#[derive(Debug, Clone, Copy)]
pub(crate) struct List<'a> {
    name: &'static str,
    pub(crate) nil: bool,
    data: &'a [Data],
    start: usize,
    len: usize,
    cap: usize,
}

static NIL: Data = Data::Null;

impl<'a> List<'a> {
    pub(super) fn new(data: &'a [Data], name: &'static str, nil: bool) -> Self {
        Self {
            name,
            nil,
            data,
            start: 0,
            len: data.len(),
            cap: decoded_list_cap(data.len()),
        }
    }

    /// Like reflect.Value.Pointer, a slice points at the first element of its range.
    pub(crate) fn as_ptr(&self) -> *const Data {
        self.data.as_ptr().wrapping_add(self.start)
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// `reflect.Value.Cap`.
    pub(crate) fn cap(&self) -> usize {
        self.cap
    }

    pub(crate) fn get(&self, i: usize) -> Option<&'a Data> {
        (i < self.len).then(|| self.data.get(self.start + i).unwrap_or(&NIL))
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &'a Data> + use<'a> {
        let this = *self;
        (0..self.len).filter_map(move |i| this.get(i))
    }

    /// `reflect.Value.Slice3(i, j, k)` (`k` is the capacity for `Slice`); the caller checks
    /// `i <= j <= k <= cap`.
    pub(crate) fn slice(self, i: usize, j: usize, k: usize) -> Self {
        Self {
            name: self.name,
            nil: self.nil,
            data: self.data,
            start: self.start + i,
            len: j - i,
            cap: k - i,
        }
    }
}

/// The capacity of the `[]interface{}` that `cue.Value.Decode` builds for a list of `n`
/// elements by appending them one at a time to a nil slice.
fn decoded_list_cap(n: usize) -> usize {
    const ELEM: usize = 16; // an interface value
    let mut cap = 0;
    while cap < n {
        cap = roundupsize(next_slice_cap(cap + 1, cap) * ELEM, false) / ELEM;
    }
    cap
}

/// The capacity of `bytes.Clone` of `n` bytes: `append([]byte{}, b...)`.
fn bytes_clone_cap(n: usize) -> usize {
    if n == 0 {
        0
    } else {
        roundupsize(next_slice_cap(n, 0), true)
    }
}

/// Go's `runtime.nextslicecap`.
fn next_slice_cap(new_len: usize, old_cap: usize) -> usize {
    const THRESHOLD: usize = 256;
    let double = old_cap + old_cap;
    if new_len > double {
        return new_len;
    }
    if old_cap < THRESHOLD {
        return double;
    }
    let mut cap = old_cap;
    while cap < new_len {
        cap += (cap + 3 * THRESHOLD) >> 2;
    }
    cap
}

/// Go's `runtime.roundupsize` (go1.27, 64-bit): the size class (or page multiple) an allocation
/// of `size` bytes gets, minus the malloc header of a pointerful object over 512 bytes.
/// `SizeToSizeClass8`/`SizeToSizeClass128` map a size to the smallest class that holds it,
/// which is what the search below finds.
fn roundupsize(size: usize, noscan: bool) -> usize {
    const MAX_SMALL_SIZE: usize = 32768;
    const MALLOC_HEADER_SIZE: usize = 8;
    const MIN_SIZE_FOR_MALLOC_HEADER: usize = 512;
    const PAGE_SIZE: usize = 8192;
    const SIZE_CLASSES: [usize; 68] = [
        0, 8, 16, 24, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 288,
        320, 352, 384, 416, 448, 480, 512, 576, 640, 704, 768, 896, 1024, 1152, 1280, 1408, 1536,
        1792, 2048, 2304, 2688, 3072, 3200, 3456, 4096, 4864, 5376, 6144, 6528, 6784, 6912, 8192,
        9472, 9728, 10240, 10880, 12288, 13568, 14336, 16384, 18432, 19072, 20480, 21760, 24576,
        27264, 28672, 32768,
    ];
    if size <= MAX_SMALL_SIZE - MALLOC_HEADER_SIZE {
        let mut req = size;
        if !noscan && req > MIN_SIZE_FOR_MALLOC_HEADER {
            req += MALLOC_HEADER_SIZE;
        }
        let class = SIZE_CLASSES[SIZE_CLASSES.partition_point(|&c| c < req)];
        return class - (req - size);
    }
    size.div_ceil(PAGE_SIZE) * PAGE_SIZE
}

/// A `reflect.Value` as `text/template` sees it.
#[derive(Debug, Clone)]
pub(crate) enum Val<'a> {
    /// The zero `reflect.Value`.
    Invalid,
    /// `missingVal`: no final pipeline argument.
    Missing,
    /// A nil `interface{}`.
    Nil,
    /// A value and its declared interface type while still boxed.
    V(Go<'a>, Option<&'static str>),
}

/// The `reflect.Kind`s the executor distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Bool,
    Int,
    Uint,
    Float,
    Complex,
    String,
    Slice,
    Map,
    Pointer,
}

impl<'a> Go<'a> {
    /// The value inside an `interface{}` holding `d`; `None` for null.
    pub(crate) fn of(d: &'a Data) -> Option<Go<'a>> {
        Some(match d {
            Data::Null => return None,
            Data::Object(o) => Go::Object(o),
            Data::Bool(b) => Go::Bool(*b),
            Data::GoInt(i) => Go::Int(*i),
            Data::Int(i) => Go::Int64(*i),
            Data::BigInt(b) => Go::Big(b),
            Data::Float(f) => Go::Float(*f),
            Data::String(s) => Go::Str(Cow::Borrowed(s.as_bytes()), "string"),
            Data::Bytes(b) => Go::Bytes(Bytes::new(b)),
            Data::List(l) => Go::List(List::new(l, "[]interface {}", false)),
            Data::Slice(name, l) => Go::List(List::new(
                l.as_deref().unwrap_or_default(),
                name,
                l.is_none(),
            )),
            Data::NamedString(name, s) => Go::Str(Cow::Borrowed(s.as_bytes()), name),
            Data::TypedMap(name, m) => {
                static EMPTY: BTreeMap<String, Data> = BTreeMap::new();
                Go::Map(m.as_ref().unwrap_or(&EMPTY), name, m.is_none())
            }
            Data::Map(m) => Go::Map(m, "map[string]interface {}", false),
        })
    }

    pub(crate) fn kind(&self) -> Kind {
        match self {
            Go::Bool(_) => Kind::Bool,
            Go::Int(_) | Go::Int64(_) => Kind::Int,
            Go::Uint8(_) => Kind::Uint,
            Go::Float(_) => Kind::Float,
            Go::Complex(..) => Kind::Complex,
            Go::Str(_, _) => Kind::String,
            Go::Bytes(_) | Go::List(_) => Kind::Slice,
            Go::Map(..) => Kind::Map,
            Go::Object(o) if o.integer.is_some() => Kind::Int,
            Go::Big(_) | Go::Object(_) | Go::Reference(..) | Go::Stringer(..) => Kind::Pointer,
        }
    }

    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Go::Bool(_) => "bool",
            Go::Int(_) => "int",
            Go::Int64(_) => "int64",
            Go::Uint8(_) => "uint8",
            Go::Float(_) => "float64",
            Go::Complex(..) => "complex128",
            Go::Str(_, name) | Go::Map(_, name, _) | Go::Reference(name, ..) => name,
            Go::Bytes(_) => "[]uint8",
            Go::List(l) => l.name,
            Go::Big(_) => "*big.Int",
            Go::Object(o) => o.name,
            Go::Stringer(_, s) => s.name,
        }
    }

    /// `reflect.Value.Len` for the kinds that have one.
    pub(crate) fn len(&self) -> Option<usize> {
        match self {
            Go::Str(s, _) => Some(s.len()),
            Go::Bytes(b) => Some(b.len()),
            Go::List(l) => Some(l.len()),
            Go::Map(m, ..) => Some(m.len()),
            _ => None,
        }
    }
}

impl<'a> Val<'a> {
    /// The value boxed in an `interface{}`, as stored in a list or map.
    pub(crate) fn elem(d: &'a Data) -> Val<'a> {
        match Go::of(d) {
            Some(g) => Val::V(g, Some("interface {}")),
            None => Val::Nil,
        }
    }

    pub(crate) fn go(g: Go<'a>) -> Val<'a> {
        Val::V(g, None)
    }

    pub(crate) fn str(s: impl Into<Cow<'a, [u8]>>) -> Val<'a> {
        Val::V(Go::Str(s.into(), "string"), None)
    }

    pub(crate) fn is_valid(&self) -> bool {
        !matches!(self, Val::Invalid)
    }

    /// `indirectInterface`: unbox an interface; a nil interface becomes invalid.
    pub(crate) fn indirect_interface(self) -> Val<'a> {
        match self {
            Val::Nil => Val::Invalid,
            Val::V(g, _) => Val::go(g),
            v => v,
        }
    }

    /// `reflect.Value.Type().String()`; `None` for an invalid value.
    pub(crate) fn type_name(&self) -> Option<&'static str> {
        match self {
            Val::Invalid => None,
            Val::Missing => Some("template.missingValType"),
            Val::Nil => Some("interface {}"),
            Val::V(_, Some(name)) => Some(name),
            Val::V(g, None) => Some(g.type_name()),
        }
    }
}
