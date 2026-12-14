//! CUE package `text/template`: a port of Go's `text/template` (Go 1.27, as in `cue` v0.18.0).
//!
//! Templates see only the builtin functions. Data is a [`Data`] tree, the shape
//! `cue.Value.Decode` gives an `interface{}`. Errors are Go's messages, e.g.
//! `template: :1:2: executing "" at <.x.y>: nil pointer evaluating interface {}.y`.

mod exec;
mod fmt;
mod funcs;
mod lex;
mod node;
mod parse;
pub(crate) mod stack;
mod strconv;
mod unicode;
mod value;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::StdError;

pub(crate) use strconv::quote;
pub(crate) use unicode::decode_rune;
pub use value::{Argument, Data, Method, Object, Parameter};

/// Go's `fmt.Sprintf` for string arguments, including named types for `%T`.
pub fn sprintf_strings<'a>(
    format: &[u8],
    args: impl Iterator<Item = (&'static str, std::borrow::Cow<'a, [u8]>)>,
) -> Vec<u8> {
    let args: Vec<_> = args
        .map(|(name, bytes)| Some(value::Go::Str(bytes, name)))
        .collect();
    fmt::sprintf(format, &args)
}

/// Field name, Go pointer type and the referenced host value.
pub type PointerField<'a> = (&'static str, &'static str, &'a (dyn std::fmt::Debug + Sync));

/// A string or a Go Stringer with pointer fields. The references are only
/// borrowed for the duration of formatting, including indexed arguments.
#[derive(Debug)]
pub struct StringArg<'a> {
    pub name: &'static str,
    pub text: &'a [u8],
    pub fields: Vec<PointerField<'a>>,
}

/// Like [`sprintf_strings`], but also accept a Stringer's underlying fields
/// for directives such as `%#v` that bypass its String method.
pub fn sprintf_args(format: &[u8], args: &[StringArg<'_>]) -> Vec<u8> {
    sprintf_args_with_fields(format, args, &|_, _| None)
}

/// A field of a struct reached through a pointer during invalid verb reporting.
/// Pointers borrow the actual target until the end of the format operation.
#[derive(Debug)]
pub enum ReferenceField<'a> {
    Nil,
    Pointer(&'a (dyn std::fmt::Debug + Sync)),
    Int(i64),
    Bool(bool),
    List(Vec<ReferenceField<'a>>),
}

/// As [`sprintf_args`], but resolve the pointed-to struct when Go's
/// `fmt.badVerb` restarts reflection at depth zero. The callback receives
/// the argument and field indices, both zero-based. Return `None` if the
/// target has no available structural representation.
pub fn sprintf_args_with_fields<'a>(
    format: &[u8],
    args: &[StringArg<'_>],
    fields: &'a dyn Fn(usize, usize) -> Option<Vec<ReferenceField<'a>>>,
) -> Vec<u8> {
    let args: Vec<_> = args
        .iter()
        .enumerate()
        .map(|(index, arg)| {
            Some(if arg.fields.is_empty() {
                value::Go::Str(arg.text.into(), arg.name)
            } else {
                value::Go::Stringer(index, arg)
            })
        })
        .collect();
    fmt::sprintf_with_fields(format, &args, fields)
}

/// A parsed template: its source and every tree it defines.
#[derive(Debug)]
struct Parsed {
    text: Box<str>,
    trees: parse::TreeSet,
}

type CacheEntry = Result<Arc<Parsed>, String>;

/// ponytail: cleared wholesale when full; an LRU only pays off with more than 256 hot templates.
const CACHE_CAP: usize = 256;

fn parse_cached(text: &str) -> CacheEntry {
    static CACHE: OnceLock<Mutex<HashMap<Box<str>, CacheEntry>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Ok(c) = cache.lock()
        && let Some(e) = c.get(text)
    {
        return e.clone();
    }
    let entry = parse::parse("", text).map(|trees| {
        Arc::new(Parsed {
            text: text.into(),
            trees,
        })
    });
    if let Ok(mut c) = cache.lock() {
        if c.len() >= CACHE_CAP {
            c.clear();
        }
        c.insert(text.into(), entry.clone());
    }
    entry
}

/// `template.Execute(templ, data)`.
///
/// Go strings may hold any bytes (e.g. after `slice`); invalid UTF-8 in the output is replaced
/// by U+FFFD.
pub fn execute(templ: &str, data: &Data) -> Result<String, StdError> {
    let parsed = parse_cached(templ).map_err(StdError::new)?;
    render("", &parsed, data, &|_| None)
}

/// A named template parsed once for execution with multiple receivers.
#[derive(Debug)]
pub struct Template {
    name: String,
    parsed: Parsed,
}

impl Template {
    pub fn parse(name: &str, text: &str) -> Result<Self, StdError> {
        let trees = parse::parse(name, text).map_err(StdError::new)?;
        Ok(Self {
            name: name.into(),
            parsed: Parsed {
                text: text.into(),
                trees,
            },
        })
    }

    pub fn execute(&self, data: &Data, references: &[Data]) -> Result<String, StdError> {
        self.execute_with(data, &|i| references.get(i).cloned())
    }

    /// The receiver can add syntax and references during execution.
    pub fn execute_with(
        &self,
        data: &Data,
        references: &(dyn Fn(usize) -> Option<Data> + Sync),
    ) -> Result<String, StdError> {
        render(&self.name, &self.parsed, data, references)
    }
}

fn render(
    name: &str,
    parsed: &Parsed,
    data: &Data,
    references: &(dyn Fn(usize) -> Option<Data> + Sync),
) -> Result<String, StdError> {
    let Some(root) = parsed.trees.get(name) else {
        return Err(StdError::new(format!(
            "template: {name}: {name:?} is an incomplete or empty template"
        )));
    };
    // Method results can be retained in template variables until rendering ends.
    let results = boxcar::Vec::new();
    let mut state = exec::State::new(
        name,
        &parsed.trees,
        &parsed.text,
        data,
        references,
        &results,
    );
    let dot = value::Val::elem(data).indirect_interface();
    // The parser rejects break and continue outside range, so only errors escape.
    if let Err(exec::Flow::Err(e)) = state.walk_list(&dot, root) {
        return Err(StdError::new(e));
    }
    Ok(match String::from_utf8(state.out) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// `template.HTMLEscape(s)`.
pub fn html_escape(s: &str) -> String {
    String::from_utf8_lossy(&funcs::html_escape(s.as_bytes())).into_owned()
}

/// `template.JSEscape(s)`.
pub fn js_escape(s: &str) -> String {
    String::from_utf8_lossy(&funcs::js_escape(s.as_bytes())).into_owned()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Data, execute};

    #[test]
    fn deep_nesting_does_not_overflow() {
        let parens = format!("{{{{{}1{}}}}}", "(".repeat(20_000), ")".repeat(20_000));
        let err = execute(&parens, &Data::Null).unwrap_err();
        assert!(
            err.message().contains("max expression depth exceeded"),
            "{err}"
        );
        let ifs = format!("{}x{}", "{{if 1}}".repeat(20_000), "{{end}}".repeat(20_000));
        assert_eq!(execute(&ifs, &Data::Null).unwrap(), "x");
    }
}
