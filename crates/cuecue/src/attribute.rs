//! Attribute arguments and selection, following cue/attribute.go and internal/attrs.go.

use crate::Attr;
use cuecue_load::{AttrField, ParsedAttr, parse_attr};
use std::fmt;

/// Attribute locations for [`crate::Context::attributes`]. Combine locations with `|`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttrKind(u8);

impl AttrKind {
    /// An attribute on a field, as in `a: 1 @tag(x)`.
    pub const FIELD: Self = Self(1);
    /// An attribute inside a struct, as in `a: { @tag(x) }`.
    pub const DECL: Self = Self(2);
    /// Field and declaration attributes.
    pub const VALUE: Self = Self(Self::FIELD.0 | Self::DECL.0);

    pub fn contains(self, kind: Self) -> bool {
        self.0 & kind.0 == kind.0
    }
}

impl std::ops::BitOr for AttrKind {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// One argument from [`Attribute::args`].
#[derive(Clone, Copy, Debug)]
pub struct AttributeArg<'a>(&'a AttrField);

impl<'a> AttributeArg<'a> {
    /// The key as written, or an empty string for a positional argument.
    pub fn key(self) -> &'a str {
        self.0.key.as_deref().unwrap_or_default()
    }

    /// The trimmed value with any quotes intact.
    pub fn value(self) -> &'a str {
        let text = self.0.text.trim();
        if text == self.0.value {
            return text;
        }
        // The scanner already located the key. It can contain nested or quoted '='.
        text[self.key().len()..]
            .trim_start()
            .strip_prefix('=')
            .map_or(text, str::trim_start)
    }

    /// The value with a valid CUE string literal unquoted.
    pub fn as_string(&self) -> &'a str {
        &self.0.value
    }
}

/// A field or declaration attribute with its original text and parsed arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    raw: Attr,
    kind: AttrKind,
    parsed: ParsedAttr,
}

impl fmt::Display for Attribute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{}({})", self.name(), self.contents())
    }
}

impl Attribute {
    pub(crate) fn new(raw: Attr, kind: AttrKind) -> Self {
        Self {
            parsed: parse_attr(&raw.body),
            raw,
            kind,
        }
    }

    pub(crate) fn missing(name: &str) -> Self {
        let key = cuecue_stdlib::text::strconv::quote(name);
        Self {
            raw: Attr {
                name: name.into(),
                body: String::new(),
            },
            kind: AttrKind::FIELD,
            parsed: ParsedAttr {
                fields: Vec::new(),
                err: Some(format!("attribute {key} does not exist")),
            },
        }
    }

    pub fn name(&self) -> &str {
        &self.raw.name
    }

    /// The original text between the parentheses.
    pub fn contents(&self) -> &str {
        &self.raw.body
    }

    pub fn kind(&self) -> AttrKind {
        self.kind
    }

    /// The lookup or parsing error, if any.
    pub fn err(&self) -> Option<&str> {
        self.parsed.err.as_deref()
    }

    pub fn num_args(&self) -> usize {
        self.parsed.fields.len()
    }

    /// The key and unquoted value. A positional argument occupies the first slot.
    pub fn arg(&self, pos: usize) -> Option<(&str, &str)> {
        let field = self.parsed.fields.get(pos)?;
        Some(match &field.key {
            Some(key) => (key, &field.value),
            None => (&field.value, ""),
        })
    }

    /// Arguments from `pos` onwards, including empty arguments.
    pub fn args(&self, pos: usize) -> impl ExactSizeIterator<Item = AttributeArg<'_>> {
        self.parsed.fields.iter().skip(pos).map(AttributeArg)
    }

    /// The complete argument, including its surrounding whitespace.
    pub fn raw_arg(&self, pos: usize) -> Option<&str> {
        self.parsed.fields.get(pos).map(|field| field.text.as_str())
    }

    fn fields_from(&self, pos: usize) -> Result<&[AttrField], String> {
        if let Some(err) = self.err() {
            return Err(err.into());
        }
        self.parsed
            .fields
            .get(pos..)
            .ok_or_else(|| "field does not exist".into())
    }

    fn field(&self, pos: usize) -> Result<&AttrField, String> {
        self.fields_from(pos)?
            .first()
            .ok_or_else(|| "field does not exist".into())
    }

    /// An unquoted positional argument, or the full original `key=value` argument.
    pub fn string(&self, pos: usize) -> Result<&str, String> {
        let field = self.field(pos)?;
        Ok(if field.key.is_some() {
            &field.text
        } else {
            &field.value
        })
    }

    /// Parse the original argument as a CUE number and require an exact signed integer.
    pub fn int(&self, pos: usize) -> Result<i64, String> {
        cuecue_num::parse_literal(&self.field(pos)?.text)
            .map_err(|e| e.to_string())?
            .value()
            .int64()
    }

    /// Check for a positional argument equal to `key` at or after `pos`.
    pub fn flag(&self, pos: usize, key: &str) -> Result<bool, String> {
        Ok(self
            .fields_from(pos)?
            .iter()
            .any(|f| f.key.is_none() && f.value == key))
    }

    /// Find the first matching key at or after `pos`. An empty key selects a positional argument.
    pub fn lookup(&self, pos: usize, key: &str) -> Result<Option<&str>, String> {
        Ok(self
            .fields_from(pos)?
            .iter()
            .find(|f| f.key.as_deref().unwrap_or_default() == key)
            .map(|f| f.value.as_str()))
    }
}
