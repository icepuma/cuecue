//! The builtin template functions (Go 1.27 `text/template/funcs.go`).

use std::borrow::Cow;

use super::exec::{Ind, fmt_val, indirect_val, is_true};
use super::fmt::{self, Arg};
use super::unicode::decode_rune;
use super::value::{Go, Kind, Val};

/// A builtin's parameter type, as far as argument evaluation cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParamType {
    /// `reflect.Value`
    Value,
    /// `any`
    Any,
    String,
}

#[derive(Debug)]
pub(crate) struct Signature {
    pub(crate) params: &'static [ParamType],
    pub(crate) variadic: bool,
}

pub(crate) fn signature(name: &str) -> Signature {
    use ParamType::{Any, String, Value};
    let (params, variadic): (&'static [ParamType], bool) = match name {
        "and" | "or" | "call" | "index" | "slice" | "eq" => (&[Value, Value], true),
        "html" | "js" | "urlquery" | "print" | "println" => (&[Any], true),
        "printf" => (&[String, Any], true),
        "len" | "not" => (&[Value], false),
        _ => (&[Value, Value], false),
    };
    Signature { params, variadic }
}

fn to_arg<'a>(v: &Val<'a>) -> Arg<'a> {
    match v {
        Val::V(g, _) => Some(g.clone()),
        _ => None,
    }
}

fn owned<'a>(b: Vec<u8>) -> Val<'a> {
    Val::str(Cow::Owned(b))
}

/// The builtin `call`: CUE data never holds functions.
pub(crate) fn call<'a>(name: &str, argv: &[Val<'a>]) -> Result<Val<'a>, String> {
    match argv.first().cloned().map(Val::indirect_interface) {
        None | Some(Val::Invalid) => Err("call of nil".into()),
        Some(v) => Err(format!(
            "non-function {name} of type {}",
            v.type_name().unwrap_or("<nil>")
        )),
    }
}

#[allow(clippy::similar_names)]
pub(crate) fn call_builtin<'a>(name: &str, argv: Vec<Val<'a>>) -> Result<Val<'a>, String> {
    match name {
        "index" => index(argv),
        "slice" => slice(argv),
        "len" => length(argv.into_iter().next().unwrap_or(Val::Invalid)),
        "not" => Ok(Val::go(Go::Bool(!truth(&argv[0])))),
        "eq" => eq(&argv[0], &argv[1..]).map(|b| Val::go(Go::Bool(b))),
        "ne" => eq(&argv[0], &argv[1..2]).map(|b| Val::go(Go::Bool(!b))),
        "lt" => lt(&argv[0], &argv[1]).map(|b| Val::go(Go::Bool(b))),
        "le" => le(&argv[0], &argv[1]).map(|b| Val::go(Go::Bool(b))),
        "gt" => le(&argv[0], &argv[1]).map(|b| Val::go(Go::Bool(!b))),
        "ge" => lt(&argv[0], &argv[1]).map(|b| Val::go(Go::Bool(!b))),
        "print" => Ok(owned(fmt::sprint(
            &argv.iter().map(to_arg).collect::<Vec<_>>(),
        ))),
        "println" => Ok(owned(fmt::sprintln(
            &argv.iter().map(to_arg).collect::<Vec<_>>(),
        ))),
        "printf" => {
            let layout = match &argv[0] {
                Val::V(Go::Str(s, _), _) => s.clone(),
                _ => Cow::Borrowed(&[][..]),
            };
            let args: Vec<_> = argv[1..].iter().map(to_arg).collect();
            Ok(owned(fmt::sprintf(&layout, &args)))
        }
        "html" => Ok(owned(html_escape(&eval_args(&argv)).into_owned())),
        "js" => Ok(owned(js_escape(&eval_args(&argv)).into_owned())),
        "urlquery" => Ok(owned(query_escape(&eval_args(&argv)))),
        _ => Err(format!("unknown builtin {name}")),
    }
}

fn truth(v: &Val<'_>) -> bool {
    is_true(&v.clone().indirect_interface())
}

/// `indexArg`.
fn index_arg(index: &Val<'_>, cap: usize) -> Result<usize, String> {
    let x = match index {
        Val::V(Go::Int(i) | Go::Int64(i), false) => *i,
        Val::V(Go::Object(o), false) if let Some(i) = o.integer_value() => i,
        Val::V(Go::Uint8(u), false) => i64::from(*u),
        Val::Invalid => return Err("cannot index slice/array with nil".into()),
        v => {
            return Err(format!(
                "cannot index slice/array with type {}",
                v.type_name().unwrap_or("<nil>")
            ));
        }
    };
    match usize::try_from(x) {
        Ok(i) if i <= cap => Ok(i),
        _ => Err(format!("index out of range: {x}")),
    }
}

fn index(argv: Vec<Val<'_>>) -> Result<Val<'_>, String> {
    let mut it = argv.into_iter();
    let mut item = it.next().unwrap_or(Val::Invalid).indirect_interface();
    if !item.is_valid() {
        return Err("index of untyped nil".into());
    }
    for index in it {
        let index = index.indirect_interface();
        let (ind, is_nil) = indirect_val(item);
        if is_nil {
            return Err("index of nil pointer".into());
        }
        item = match ind {
            Ind::Go(Go::List(l)) => {
                let x = index_arg(&index, l.len())?;
                Val::elem(l.get(x).ok_or("reflect: slice index out of range")?)
            }
            Ind::Go(Go::Bytes(b)) => {
                let x = index_arg(&index, b.len())?;
                Val::go(Go::Uint8(
                    *b.get(x).ok_or("reflect: slice index out of range")?,
                ))
            }
            Ind::Go(Go::Str(s, _)) => {
                let x = index_arg(&index, s.len())?;
                Val::go(Go::Uint8(
                    *s.get(x).ok_or("reflect: string index out of range")?,
                ))
            }
            Ind::Go(Go::Map(m, ..)) => {
                let key = match &index {
                    Val::Invalid => return Err("value is nil; should be of type string".into()),
                    Val::V(Go::Str(k, _), _) => k,
                    v => {
                        return Err(format!(
                            "value has type {}; should be string",
                            v.type_name().unwrap_or("<nil>")
                        ));
                    }
                };
                std::str::from_utf8(key)
                    .ok()
                    .and_then(|k| m.get(k))
                    .map_or(Val::Nil, Val::elem)
            }
            other => return Err(format!("can't index item of type {}", other.type_name())),
        };
    }
    Ok(item)
}

fn slice(argv: Vec<Val<'_>>) -> Result<Val<'_>, String> {
    let mut it = argv.into_iter();
    let item = it.next().unwrap_or(Val::Invalid).indirect_interface();
    if !item.is_valid() {
        return Err("slice of untyped nil".into());
    }
    let (ind, is_nil) = indirect_val(item);
    if is_nil {
        return Err("slice of nil pointer".into());
    }
    let indexes: Vec<Val<'_>> = it.collect();
    if indexes.len() > 3 {
        return Err(format!("too many slice indexes: {}", indexes.len()));
    }
    let (len, cap) = match &ind {
        Ind::Go(Go::Str(s, _)) => {
            if indexes.len() == 3 {
                return Err("cannot 3-index slice a string".into());
            }
            (s.len(), s.len())
        }
        Ind::Go(Go::List(l)) => (l.len(), l.cap()),
        Ind::Go(Go::Bytes(b)) => (b.len(), b.cap()),
        other => return Err(format!("can't slice item of type {}", other.type_name())),
    };
    let mut idx = [0, len, cap];
    for (i, index) in indexes.iter().enumerate() {
        idx[i] = index_arg(index, cap)?;
    }
    if idx[0] > idx[1] {
        return Err(format!("invalid slice index: {} > {}", idx[0], idx[1]));
    }
    if indexes.len() == 3 && idx[1] > idx[2] {
        return Err(format!("invalid slice index: {} > {}", idx[1], idx[2]));
    }
    let [i, j, k] = idx;
    Ok(Val::go(match ind {
        Ind::Go(Go::Str(s, ty)) => Go::Str(sub(s, i, j), ty),
        Ind::Go(Go::Bytes(b)) => Go::Bytes(b.slice(i, j, k)),
        Ind::Go(Go::List(l)) => Go::List(l.slice(i, j, k)),
        _ => return Err("unreachable".into()),
    }))
}

fn sub(c: Cow<'_, [u8]>, i: usize, j: usize) -> Cow<'_, [u8]> {
    match c {
        Cow::Borrowed(b) => Cow::Borrowed(&b[i..j]),
        Cow::Owned(b) => Cow::Owned(b[i..j].to_vec()),
    }
}

fn length(item: Val<'_>) -> Result<Val<'_>, String> {
    let (ind, is_nil) = indirect_val(item);
    if is_nil {
        return Err("len of nil pointer".into());
    }
    match ind {
        Ind::Go(Go::Str(s, _)) => Ok(int(s.len())),
        Ind::Go(Go::Bytes(b)) => Ok(int(b.len())),
        Ind::Go(Go::List(l)) => Ok(int(l.len())),
        Ind::Go(Go::Map(m, ..)) => Ok(int(m.len())),
        Ind::Invalid => Err("reflect: call of reflect.Value.Type on zero Value".into()),
        other => Err(format!("len of type {}", other.type_name())),
    }
}

fn int<'a>(n: usize) -> Val<'a> {
    Val::go(Go::Int(i64::try_from(n).unwrap_or(i64::MAX)))
}

// ---- comparison ----

#[derive(Debug, Clone, Copy, PartialEq)]
enum Basic<'b> {
    Bool(bool),
    Complex(f64, f64),
    Int(i64),
    Float(f64),
    String(&'b [u8]),
    Uint(u64),
}

fn basic<'b>(v: &'b Val<'_>) -> Option<Basic<'b>> {
    let Val::V(g, _) = v else {
        return None;
    };
    Some(match g {
        Go::Bool(b) => Basic::Bool(*b),
        Go::Int(i) | Go::Int64(i) => Basic::Int(*i),
        Go::Object(o) => Basic::Int(o.integer_value()?),
        Go::Uint8(u) => Basic::Uint(u64::from(*u)),
        Go::Float(f) => Basic::Float(*f),
        Go::Complex(r, i) => Basic::Complex(*r, *i),
        Go::Str(s, _) => Basic::String(s),
        _ => return None,
    })
}

fn same_kind(a: Option<Basic<'_>>, b: Option<Basic<'_>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => std::mem::discriminant(&a) == std::mem::discriminant(&b),
        _ => false,
    }
}

fn type_of(v: &Val<'_>) -> &'static str {
    v.type_name().unwrap_or("<nil>")
}

fn kind(v: &Val<'_>) -> Option<Kind> {
    match v {
        Val::V(g, false) => Some(g.kind()),
        Val::V(_, true) | Val::Nil => Some(Kind::Pointer),
        _ => None,
    }
}

fn is_nil(v: &Val<'_>) -> bool {
    match v {
        Val::Invalid | Val::Nil | Val::V(Go::Map(_, _, true), _) => true,
        Val::V(Go::List(l), _) => l.nil,
        Val::V(Go::Object(o), _) => o.nil,
        _ => false,
    }
}

fn eq(arg1: &Val<'_>, arg2: &[Val<'_>]) -> Result<bool, String> {
    let a1 = arg1.clone().indirect_interface();
    if arg2.is_empty() {
        return Err("missing argument for comparison".into());
    }
    let k1 = basic(&a1);
    for arg in arg2 {
        let a = arg.clone().indirect_interface();
        let k2 = basic(&a);
        let truth = if same_kind(k1, k2) {
            match (k1, k2) {
                (Some(Basic::Bool(x)), Some(Basic::Bool(y))) => x == y,
                (Some(Basic::Complex(r1, i1)), Some(Basic::Complex(r2, i2))) => {
                    r1 == r2 && i1 == i2
                }
                (Some(Basic::Float(x)), Some(Basic::Float(y))) => x == y,
                (Some(Basic::Int(x)), Some(Basic::Int(y))) => x == y,
                (Some(Basic::String(x)), Some(Basic::String(y))) => x == y,
                (Some(Basic::Uint(x)), Some(Basic::Uint(y))) => x == y,
                _ => {
                    let (ka, kb) = (kind(&a1), kind(&a));
                    if ka != kb && ka.is_some() && kb.is_some() {
                        return Err(format!(
                            "non-comparable types {}: {}, {}: {}",
                            fmt_val('s', &a1),
                            type_of(&a1),
                            type_of(&a),
                            fmt_val('v', &a)
                        ));
                    }
                    if is_nil(&a1) || is_nil(&a) {
                        is_nil(&a) == is_nil(&a1)
                    } else if let (Val::V(Go::Object(x), _), Val::V(Go::Object(y), _)) = (&a1, &a) {
                        if y.elements.is_some() {
                            return Err(format!(
                                "non-comparable type {}: {}",
                                fmt_val('s', &a),
                                type_of(&a)
                            ));
                        }
                        x == y
                    } else if let (Val::V(Go::Big(x), _), Val::V(Go::Big(y), _)) = (&a1, &a) {
                        std::ptr::eq(*x, *y)
                    } else {
                        return Err(format!(
                            "non-comparable type {}: {}",
                            fmt_val('s', &a),
                            type_of(&a)
                        ));
                    }
                }
            }
        } else {
            match (k1, k2) {
                (Some(Basic::Int(x)), Some(Basic::Uint(y))) => x >= 0 && x.cast_unsigned() == y,
                (Some(Basic::Uint(x)), Some(Basic::Int(y))) => y >= 0 && x == y.cast_unsigned(),
                _ => {
                    if a1.is_valid() && a.is_valid() {
                        return Err(format!(
                            "incompatible types for comparison: {} and {}",
                            type_of(&a1),
                            type_of(&a)
                        ));
                    }
                    false
                }
            }
        };
        if truth {
            return Ok(true);
        }
    }
    Ok(false)
}

fn lt(arg1: &Val<'_>, arg2: &Val<'_>) -> Result<bool, String> {
    const BAD: &str = "invalid type for comparison";
    let a1 = arg1.clone().indirect_interface();
    let k1 = basic(&a1).ok_or(BAD)?;
    let a2 = arg2.clone().indirect_interface();
    let k2 = basic(&a2).ok_or(BAD)?;
    Ok(match (k1, k2) {
        (Basic::Int(x), Basic::Uint(y)) => x < 0 || x.cast_unsigned() < y,
        (Basic::Uint(x), Basic::Int(y)) => y >= 0 && x < y.cast_unsigned(),
        (Basic::Float(x), Basic::Float(y)) => x < y,
        (Basic::Int(x), Basic::Int(y)) => x < y,
        (Basic::String(x), Basic::String(y)) => x < y,
        (Basic::Uint(x), Basic::Uint(y)) => x < y,
        _ if same_kind(Some(k1), Some(k2)) => return Err(BAD.into()),
        _ => {
            return Err(format!(
                "incompatible types for comparison: {} and {}",
                type_of(&a1),
                type_of(&a2)
            ));
        }
    })
}

fn le(arg1: &Val<'_>, arg2: &Val<'_>) -> Result<bool, String> {
    if lt(arg1, arg2)? {
        return Ok(true);
    }
    eq(arg1, std::slice::from_ref(arg2))
}

// ---- escaping ----

#[allow(clippy::similar_names)]
/// `evalArgs`: a lone string is used as is; anything else is `fmt.Sprint`ed.
fn eval_args<'b>(argv: &'b [Val<'_>]) -> Cow<'b, [u8]> {
    if let [Val::V(Go::Str(s, _), _)] = argv {
        return Cow::Borrowed(s);
    }
    let args: Vec<Arg<'_>> = argv
        .iter()
        .map(|v| match v {
            Val::V(g, _) => Some(g.clone()),
            _ => Some(Go::Str(Cow::Borrowed(b"<no value>"), "string")),
        })
        .collect();
    Cow::Owned(fmt::sprint(&args))
}

/// `template.HTMLEscapeString` over bytes.
pub(crate) fn html_escape(s: &[u8]) -> Cow<'_, [u8]> {
    if !s
        .iter()
        .any(|c| matches!(c, b'\'' | b'"' | b'&' | b'<' | b'>' | 0))
    {
        return Cow::Borrowed(s);
    }
    let mut out = Vec::with_capacity(s.len() + 16);
    for &c in s {
        match c {
            0 => out.extend_from_slice("\u{FFFD}".as_bytes()),
            b'"' => out.extend_from_slice(b"&#34;"),
            b'\'' => out.extend_from_slice(b"&#39;"),
            b'&' => out.extend_from_slice(b"&amp;"),
            b'<' => out.extend_from_slice(b"&lt;"),
            b'>' => out.extend_from_slice(b"&gt;"),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

fn js_is_special(r: u32) -> bool {
    matches!(r, 0x5C | 0x27 | 0x22 | 0x3C | 0x3E | 0x26 | 0x3D) || !(0x20..0x80).contains(&r)
}

/// `template.JSEscapeString` over bytes.
pub(crate) fn js_escape(s: &[u8]) -> Cow<'_, [u8]> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut i = 0;
    let mut any = false;
    while i < s.len() {
        let (r, n) = decode_rune(&s[i..]);
        if js_is_special(r) {
            any = true;
            break;
        }
        i += n;
    }
    if !any {
        return Cow::Borrowed(s);
    }
    let mut out = Vec::with_capacity(s.len() + 16);
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if !js_is_special(u32::from(c)) {
            out.push(c);
            i += 1;
            continue;
        }
        if c < 0x80 {
            match c {
                b'\\' => out.extend_from_slice(b"\\\\"),
                b'\'' => out.extend_from_slice(b"\\'"),
                b'"' => out.extend_from_slice(b"\\\""),
                b'<' => out.extend_from_slice(b"\\u003C"),
                b'>' => out.extend_from_slice(b"\\u003E"),
                b'&' => out.extend_from_slice(b"\\u0026"),
                b'=' => out.extend_from_slice(b"\\u003D"),
                _ => {
                    out.extend_from_slice(b"\\u00");
                    out.push(HEX[usize::from(c >> 4)]);
                    out.push(HEX[usize::from(c & 0xF)]);
                }
            }
            i += 1;
        } else {
            let (r, size) = decode_rune(&s[i..]);
            if super::unicode::is_print(r) {
                out.extend_from_slice(&s[i..i + size]);
            } else {
                out.extend_from_slice(format!("\\u{r:04X}").as_bytes());
            }
            i += size;
        }
    }
    Cow::Owned(out)
}

/// `url.QueryEscape`.
fn query_escape(s: &[u8]) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(s.len());
    for &c in s {
        match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(c),
            b' ' => out.push(b'+'),
            _ => {
                out.push(b'%');
                out.push(HEX[usize::from(c >> 4)]);
                out.push(HEX[usize::from(c & 0xF)]);
            }
        }
    }
    out
}
