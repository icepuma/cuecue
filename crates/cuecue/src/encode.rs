//! Serialize Rust values directly into the evaluator's host expressions.

use std::borrow::Cow;

use cuecue_eval::{HostExpr, Runtime, grow_stack};
use serde::ser::{self, Serialize, Serializer};

use crate::{Context, Error, MAX_NESTING_DEPTH, Value};

/// Options for [`Context::encode_with`].
#[derive(Clone, Copy, Debug, Default)]
pub struct EncodeOptions {
    /// Encode `None` as `_` instead of `null`, including in nested values.
    /// Unit values still encode as `null`.
    pub nil_is_any: bool,
}

impl Context {
    /// Encode a Serde value as CUE data without parsing source text.
    ///
    /// Unit and `None` become null. Use `skip_serializing_if` to omit a field.
    /// Serde byte buffers become CUE bytes. Sequences, including ordinary
    /// `Vec<u8>` values, become lists. Map keys must serialize as strings,
    /// characters, integers or unit variants. Maps are sorted by label.
    /// Non-finite floats and values nested more than 10,000 levels fail.
    pub fn encode<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<Value, Error> {
        self.encode_with(value, EncodeOptions::default())
    }

    /// Encode a Serde value using the supplied options.
    pub fn encode_with<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
        options: EncodeOptions,
    ) -> Result<Value, Error> {
        let expr = value.serialize(Encoder {
            options,
            rt: &mut self.rt,
            depth: 0,
        })?;
        Ok(self.id.value(self.rt.host_fill(&[], expr)))
    }
}

struct Encoder<'a> {
    rt: &'a mut Runtime,
    options: EncodeOptions,
    depth: usize,
}

type Encoded = Result<HostExpr, Error>;

fn nested(depth: usize) -> Result<usize, Error> {
    if depth >= MAX_NESTING_DEPTH {
        return Err(Error::msg(format!(
            "exceeded max nesting depth of {MAX_NESTING_DEPTH}"
        )));
    }
    Ok(depth + 1)
}

impl Encoder<'_> {
    fn child<T: Serialize + ?Sized>(&mut self, value: &T) -> Encoded {
        let depth = nested(self.depth)?;
        grow_stack(|| {
            value.serialize(Encoder {
                rt: self.rt,
                depth,
                options: self.options,
            })
        })
    }

    fn number(&mut self, text: &str) -> Encoded {
        self.rt
            .host_number(text)
            .map_err(|e| Error::msg(e.to_string()))
    }

    // Host floats carry a sign bit even for zero. Parsing a CUE literal
    // would discard it. Format at the original width before conversion.
    fn float(self, value: impl std::fmt::LowerExp) -> Encoded {
        let decimal = format!("{value:e}")
            .parse::<cuecue_num::Decimal>()
            .map_err(|e| Error::msg(e.to_string()))?;
        if !decimal.is_finite() {
            return Err(Error::msg("non-finite float"));
        }
        Ok(self
            .rt
            .host_num(crate::Num::new(crate::NumKind::Float, decimal)))
    }

    fn wrap(&mut self, variant: Option<&str>, value: HostExpr) -> HostExpr {
        match variant {
            Some(name) => self.rt.host_struct(&[(name, value)]),
            None => value,
        }
    }
}

macro_rules! small_integers {
    ($($method:ident: $ty:ty),*) => {$(
        fn $method(self, value: $ty) -> Encoded {
            self.serialize_i64(i64::from(value))
        }
    )*};
}

impl<'a> Serializer for Encoder<'a> {
    type Ok = HostExpr;
    type Error = Error;
    type SerializeSeq = Sequence<'a>;
    type SerializeTuple = Sequence<'a>;
    type SerializeTupleStruct = Sequence<'a>;
    type SerializeTupleVariant = Sequence<'a>;
    type SerializeMap = Fields<'a>;
    type SerializeStruct = Fields<'a>;
    type SerializeStructVariant = Fields<'a>;

    fn serialize_bool(self, v: bool) -> Encoded {
        Ok(self.rt.host_bool(v))
    }

    small_integers!(
        serialize_i8: i8, serialize_i16: i16, serialize_i32: i32,
        serialize_u8: u8, serialize_u16: u16, serialize_u32: u32
    );

    fn serialize_i64(self, v: i64) -> Encoded {
        Ok(self.rt.host_int(v))
    }

    fn serialize_i128(mut self, v: i128) -> Encoded {
        self.number(&v.to_string())
    }

    fn serialize_u64(self, v: u64) -> Encoded {
        self.serialize_u128(u128::from(v))
    }

    fn serialize_u128(mut self, v: u128) -> Encoded {
        self.number(&v.to_string())
    }

    fn serialize_f32(self, v: f32) -> Encoded {
        self.float(v)
    }

    fn serialize_f64(self, v: f64) -> Encoded {
        self.float(v)
    }

    fn serialize_char(self, v: char) -> Encoded {
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }

    fn serialize_str(self, v: &str) -> Encoded {
        Ok(self.rt.host_string(v))
    }

    fn serialize_bytes(self, v: &[u8]) -> Encoded {
        Ok(self.rt.host_bytes(v))
    }

    fn serialize_none(self) -> Encoded {
        if self.options.nil_is_any {
            Ok(self.rt.host_top())
        } else {
            self.serialize_unit()
        }
    }

    fn serialize_some<T: Serialize + ?Sized>(mut self, value: &T) -> Encoded {
        self.child(value)
    }

    fn serialize_unit(self) -> Encoded {
        Ok(self.rt.host_null())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Encoded {
        self.serialize_unit()
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Encoded {
        self.serialize_str(variant)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        mut self,
        _: &'static str,
        value: &T,
    ) -> Encoded {
        self.child(value)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        mut self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Encoded {
        let x = self.child(value)?;
        Ok(self.wrap(Some(variant), x))
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Error> {
        Ok(Sequence {
            encoder: self,
            items: Vec::new(),
            variant: None,
        })
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Error> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, Error> {
        self.serialize_tuple(len)
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        let mut seq = self.serialize_tuple(len)?;
        seq.variant = Some(variant);
        Ok(seq)
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Error> {
        Ok(Fields {
            encoder: self,
            entries: Vec::new(),
            key: None,
            variant: None,
            number: false,
        })
    }

    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Error> {
        let mut fields = self.serialize_map(Some(len))?;
        fields.number = name == NUMBER && len == 1;
        Ok(fields)
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        let mut fields = self.serialize_map(Some(len))?;
        fields.variant = Some(variant);
        Ok(fields)
    }
}

struct Sequence<'a> {
    encoder: Encoder<'a>,
    items: Vec<HostExpr>,
    variant: Option<&'static str>,
}

macro_rules! sequence {
    ($trait:ident, $method:ident) => {
        impl ser::$trait for Sequence<'_> {
            type Ok = HostExpr;
            type Error = Error;

            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
                self.items.push(self.encoder.child(value)?);
                Ok(())
            }

            fn end(mut self) -> Encoded {
                let value = self.encoder.rt.host_list(&self.items);
                Ok(self.encoder.wrap(self.variant, value))
            }
        }
    };
}

sequence!(SerializeSeq, serialize_element);
sequence!(SerializeTuple, serialize_element);
sequence!(SerializeTupleStruct, serialize_field);
sequence!(SerializeTupleVariant, serialize_field);

// With arbitrary_precision, serde_json::Number sends its decimal text
// through a single-field Serde struct with this name and field label.
const NUMBER: &str = "$serde_json::private::Number";

struct Fields<'a> {
    encoder: Encoder<'a>,
    entries: Vec<(Cow<'static, str>, HostExpr)>,
    key: Option<String>,
    variant: Option<&'static str>,
    number: bool,
}

impl Fields<'_> {
    fn finish(mut self) -> Encoded {
        if self.number {
            let [(_, value)] = self.entries.as_slice() else {
                return Err(Error::msg("invalid arbitrary-precision number"));
            };
            return Ok(*value);
        }
        let fields: Vec<_> = self.entries.iter().map(|(k, v)| (k.as_ref(), *v)).collect();
        let value = self.encoder.rt.host_struct(&fields);
        Ok(self.encoder.wrap(self.variant, value))
    }
}

impl ser::SerializeMap for Fields<'_> {
    type Ok = HostExpr;
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Error> {
        if self.key.is_some() {
            return Err(Error::msg("map key without a value"));
        }
        self.key = Some(key.serialize(Text::Key(self.encoder.depth))?);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let key = self
            .key
            .take()
            .ok_or_else(|| Error::msg("map value without a key"))?;
        self.entries
            .push((Cow::Owned(key), self.encoder.child(value)?));
        Ok(())
    }

    fn end(mut self) -> Encoded {
        if self.key.is_some() {
            return Err(Error::msg("map key without a value"));
        }
        self.entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        if self.entries.windows(2).any(|p| p[0].0 == p[1].0) {
            return Err(Error::msg("duplicate map label"));
        }
        self.finish()
    }
}

impl ser::SerializeStruct for Fields<'_> {
    type Ok = HostExpr;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        let x = if self.number {
            if key != NUMBER {
                return Err(Error::msg("invalid arbitrary-precision number field"));
            }
            let text = value.serialize(Text::Number)?;
            if !cuecue_encoding::json::valid(text.as_bytes()) {
                return Err(Error::msg("invalid arbitrary-precision number"));
            }
            self.encoder.number(&text)?
        } else {
            self.encoder.child(value)?
        };
        self.entries.push((Cow::Borrowed(key), x));
        Ok(())
    }

    fn end(self) -> Encoded {
        self.finish()
    }
}

impl ser::SerializeStructVariant for Fields<'_> {
    type Ok = HostExpr;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        ser::SerializeStruct::serialize_field(self, key, value)
    }

    fn end(self) -> Encoded {
        self.finish()
    }
}

// A field label can be a string or the decimal spelling of an integer.
// The arbitrary-precision number protocol accepts string data only.
enum Text {
    Key(usize),
    Number,
}

impl Text {
    fn invalid(&self) -> Error {
        Error::msg(match self {
            Self::Key(_) => "map key must be a string or integer",
            Self::Number => "expected arbitrary-precision number text",
        })
    }
}

type TextResult = Result<String, Error>;
type Impossible = ser::Impossible<String, Error>;

macro_rules! text_keys {
    ($($method:ident: $ty:ty),*) => {$(
        fn $method(self, value: $ty) -> TextResult {
            match self {
                Self::Key(_) => Ok(value.to_string()),
                Self::Number => Err(self.invalid()),
            }
        }
    )*};
}

macro_rules! reject_text {
    ($($method:ident($($arg:ty),*) -> $out:ty;)*) => {$(
        fn $method(self, $(_: $arg),*) -> Result<$out, Error> {
            Err(self.invalid())
        }
    )*};
}

impl Serializer for Text {
    type Ok = String;
    type Error = Error;
    type SerializeSeq = Impossible;
    type SerializeTuple = Impossible;
    type SerializeTupleStruct = Impossible;
    type SerializeTupleVariant = Impossible;
    type SerializeMap = Impossible;
    type SerializeStruct = Impossible;
    type SerializeStructVariant = Impossible;

    fn serialize_str(self, v: &str) -> TextResult {
        Ok(v.to_owned())
    }

    text_keys!(
        serialize_char:char,
        serialize_i8:i8, serialize_i16:i16, serialize_i32:i32, serialize_i64:i64, serialize_i128:i128,
        serialize_u8:u8, serialize_u16:u16, serialize_u32:u32, serialize_u64:u64, serialize_u128:u128
    );

    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> TextResult {
        match self {
            Self::Key(_) => Ok(variant.to_owned()),
            Self::Number => Err(self.invalid()),
        }
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> TextResult {
        match self {
            Self::Key(depth) => grow_stack(|| value.serialize(Self::Key(nested(depth)?))),
            Self::Number => Err(self.invalid()),
        }
    }

    fn serialize_some<T: Serialize + ?Sized>(self, _: &T) -> TextResult {
        Err(self.invalid())
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> TextResult {
        Err(self.invalid())
    }

    reject_text! {
        serialize_bool(bool) -> String;
        serialize_bytes(&[u8]) -> String;
        serialize_f32(f32) -> String;
        serialize_f64(f64) -> String;
        serialize_none() -> String;
        serialize_unit() -> String;
        serialize_unit_struct(&'static str) -> String;
        serialize_seq(Option<usize>) -> Impossible;
        serialize_tuple(usize) -> Impossible;
        serialize_tuple_struct(&'static str, usize) -> Impossible;
        serialize_tuple_variant(&'static str, u32, &'static str, usize) -> Impossible;
        serialize_map(Option<usize>) -> Impossible;
        serialize_struct(&'static str, usize) -> Impossible;
        serialize_struct_variant(&'static str, u32, &'static str, usize) -> Impossible;
    }
}
