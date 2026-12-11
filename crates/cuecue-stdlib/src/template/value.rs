//! Template data and the Go values the executor moves around.

use std::borrow::Cow;
use std::collections::BTreeMap;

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
    Int(i64),
    BigInt(IBig),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    List(Vec<Data>),
    Map(BTreeMap<String, Data>),
}

/// A non-nil Go value of one of the types a template can see.
#[derive(Debug, Clone)]
pub(crate) enum Go<'a> {
    Bool(bool),
    /// Go `int`: template constants and `len`.
    Int(i64),
    /// Go `int64`: integer data.
    Int64(i64),
    /// Go `uint8`: `index` of a string or byte slice.
    Uint8(u8),
    Float(f64),
    Complex(f64, f64),
    Str(Cow<'a, [u8]>),
    Bytes(Cow<'a, [u8]>),
    List(&'a [Data]),
    Map(&'a BTreeMap<String, Data>),
    Big(&'a IBig),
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
    /// A value; `true` when it is still boxed in an `interface{}` (a map or list element).
    V(Go<'a>, bool),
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
            Data::Bool(b) => Go::Bool(*b),
            Data::Int(i) => Go::Int64(*i),
            Data::BigInt(b) => Go::Big(b),
            Data::Float(f) => Go::Float(*f),
            Data::String(s) => Go::Str(Cow::Borrowed(s.as_bytes())),
            Data::Bytes(b) => Go::Bytes(Cow::Borrowed(b)),
            Data::List(l) => Go::List(l),
            Data::Map(m) => Go::Map(m),
        })
    }

    pub(crate) fn kind(&self) -> Kind {
        match self {
            Go::Bool(_) => Kind::Bool,
            Go::Int(_) | Go::Int64(_) => Kind::Int,
            Go::Uint8(_) => Kind::Uint,
            Go::Float(_) => Kind::Float,
            Go::Complex(..) => Kind::Complex,
            Go::Str(_) => Kind::String,
            Go::Bytes(_) | Go::List(_) => Kind::Slice,
            Go::Map(_) => Kind::Map,
            Go::Big(_) => Kind::Pointer,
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
            Go::Str(_) => "string",
            Go::Bytes(_) => "[]uint8",
            Go::List(_) => "[]interface {}",
            Go::Map(_) => "map[string]interface {}",
            Go::Big(_) => "*big.Int",
        }
    }

    /// `reflect.Value.Len` for the kinds that have one.
    pub(crate) fn len(&self) -> Option<usize> {
        match self {
            Go::Str(s) | Go::Bytes(s) => Some(s.len()),
            Go::List(l) => Some(l.len()),
            Go::Map(m) => Some(m.len()),
            _ => None,
        }
    }
}

impl<'a> Val<'a> {
    /// The value boxed in an `interface{}`, as stored in a list or map.
    pub(crate) fn elem(d: &'a Data) -> Val<'a> {
        match Go::of(d) {
            Some(g) => Val::V(g, true),
            None => Val::Nil,
        }
    }

    pub(crate) fn go(g: Go<'a>) -> Val<'a> {
        Val::V(g, false)
    }

    pub(crate) fn str(s: impl Into<Cow<'a, [u8]>>) -> Val<'a> {
        Val::V(Go::Str(s.into()), false)
    }

    pub(crate) fn is_valid(&self) -> bool {
        !matches!(self, Val::Invalid)
    }

    /// `indirectInterface`: unbox an interface; a nil interface becomes invalid.
    pub(crate) fn indirect_interface(self) -> Val<'a> {
        match self {
            Val::Nil => Val::Invalid,
            Val::V(g, _) => Val::V(g, false),
            v => v,
        }
    }

    /// `reflect.Value.Type().String()`; `None` for an invalid value.
    pub(crate) fn type_name(&self) -> Option<&'static str> {
        match self {
            Val::Invalid => None,
            Val::Missing => Some("template.missingValType"),
            Val::Nil | Val::V(_, true) => Some("interface {}"),
            Val::V(g, false) => Some(g.type_name()),
        }
    }
}
