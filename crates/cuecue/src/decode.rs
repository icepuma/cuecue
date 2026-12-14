//! Decode concrete CUE data directly into Rust values.
use crate::{Context, Error, Exported, Num, Value};
use cuecue_eval::grow_stack;
use serde::de::value::{
    BorrowedStrDeserializer, MapAccessDeserializer, MapDeserializer, SeqDeserializer,
};
use serde::de::{DeserializeOwned, Deserializer, IntoDeserializer, MapAccess, Visitor};
use serde::forward_to_deserialize_any;
use std::cmp::Ordering;

impl Context {
    /// Decode the regular fields of a concrete CUE value, applying defaults.
    /// Bytes stay binary. Map keys can be strings or decimal integers.
    pub fn decode<T: DeserializeOwned>(&mut self, value: Value) -> Result<T, Error> {
        T::deserialize(Input::Data(&self.export(value)?))
    }
}

enum Input<'a> {
    Data(&'a Exported),
    Key(&'a str),
}

impl<'de> IntoDeserializer<'de, Error> for Input<'de> {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

fn fields(
    entries: &[(String, Exported)],
) -> impl MapAccess<'_, Error = Error> + Deserializer<'_, Error = Error> {
    MapDeserializer::new(entries.iter().map(|(k, v)| (Input::Key(k), Input::Data(v))))
}

fn float(n: &Num) -> Result<f64, Error> {
    if n.value().is_zero() && n.value().is_negative() {
        return Ok(-0.0);
    }
    match n.float64_with_range() {
        Some((f, Ordering::Equal)) => Ok(f),
        _ => Err(Error::msg("number outside the f64 range")),
    }
}

fn number<'de, V: Visitor<'de>>(n: &Num, visitor: V) -> Result<V::Value, Error> {
    if !n.is_int() {
        return visitor.visit_f64(float(n)?);
    }
    let overflow = || Error::msg("integer outside the i128 and u128 ranges");
    let i = n.to_int().ok_or_else(overflow)?;
    if let Some(u) = i.to_u64() {
        visitor.visit_u64(u)
    } else if let Some(s) = i.to_i64() {
        visitor.visit_i64(s)
    } else if i.is_negative() {
        visitor.visit_i128(i.to_string().parse().map_err(|_| overflow())?)
    } else {
        visitor.visit_u128(i.to_string().parse().map_err(|_| overflow())?)
    }
}

// Parse only keys as integers. A string in a value position is always data.
macro_rules! integer {
    ($method:ident, $visit:ident) => {
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            if let Self::Key(k) = self {
                visitor.$visit(
                    k.parse()
                        .map_err(|e| Error::msg(format!("invalid map key {k:?}: {e}")))?,
                )
            } else {
                self.deserialize_any(visitor)
            }
        }
    };
}

impl<'de> Deserializer<'de> for Input<'de> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self {
            Self::Key(k) => visitor.visit_borrowed_str(k),
            Self::Data(Exported::Null) => visitor.visit_unit(),
            Self::Data(Exported::Bool(b)) => visitor.visit_bool(*b),
            Self::Data(Exported::Num(n)) => number(n, visitor),
            Self::Data(Exported::String(s)) => visitor.visit_borrowed_str(s),
            Self::Data(Exported::Bytes(b)) => visitor.visit_borrowed_bytes(b),
            Self::Data(Exported::List(xs)) => grow_stack(|| {
                SeqDeserializer::new(xs.iter().map(Self::Data)).deserialize_any(visitor)
            }),
            Self::Data(Exported::Struct(xs)) => grow_stack(|| fields(xs).deserialize_any(visitor)),
        }
    }

    integer!(deserialize_i8, visit_i8);
    integer!(deserialize_i16, visit_i16);
    integer!(deserialize_i32, visit_i32);
    integer!(deserialize_i64, visit_i64);
    integer!(deserialize_i128, visit_i128);
    integer!(deserialize_u8, visit_u8);
    integer!(deserialize_u16, visit_u16);
    integer!(deserialize_u32, visit_u32);
    integer!(deserialize_u64, visit_u64);
    integer!(deserialize_u128, visit_u128);

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if let Self::Data(Exported::Num(n)) = self {
            // Round the decimal directly to f32. Its shortest round-trip
            // spelling can lie just outside the exact representable range.
            let f = n
                .value()
                .to_string()
                .parse::<f32>()
                .map_err(|e| Error::msg(e.to_string()))?;
            if !f.is_finite() || (f == 0.0 && !n.value().is_zero()) {
                return Err(Error::msg("number outside the f32 range"));
            }
            visitor.visit_f32(f)
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if let Self::Data(Exported::Num(n)) = self {
            visitor.visit_f64(float(n)?)
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if matches!(self, Self::Data(Exported::Null)) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if let Self::Data(Exported::Bytes(b)) = self {
            SeqDeserializer::new(b.iter().copied()).deserialize_any(visitor)
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self {
            Self::Key(k) => visitor.visit_enum(BorrowedStrDeserializer::new(k)),
            Self::Data(Exported::String(s)) => visitor.visit_enum(BorrowedStrDeserializer::new(s)),
            Self::Data(Exported::Struct(entries)) if entries.len() == 1 => {
                grow_stack(|| visitor.visit_enum(MapAccessDeserializer::new(fields(entries))))
            }
            Self::Data(_) => Err(Error::msg(
                "expected a variant name or a single field for an enum",
            )),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool char str string bytes byte_buf unit unit_struct map struct identifier
    }
}
