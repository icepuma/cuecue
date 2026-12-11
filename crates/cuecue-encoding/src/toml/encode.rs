//! `cue export --out toml`: CUE decodes the value into Go `any` and hands it to go-toml
//! v2.4.3's encoder, ported here. Map keys come out sorted, nulls in maps are dropped, plain
//! values precede tables, non-empty lists of maps become arrays of tables, ints beyond int64
//! and floats beyond float64 become strings (their `MarshalText`), bytes become int arrays.

use std::fmt::Write as _;

use crate::data::{Kind, NodeRef};
use crate::error::{Error, Location};

fn fail(n: NodeRef<'_, '_>, message: impl Into<String>) -> Error {
    Error {
        file: n.file(),
        span: None,
        message: message.into(),
        location: Location::Span,
    }
}

const NIL: &str = "toml: cannot encode a nil interface";

fn is_nil(n: NodeRef<'_, '_>) -> bool {
    matches!(n.kind(), Kind::Null | Kind::Empty)
}

/// Go's `reflect.Type` name of what CUE decodes this to.
fn go_type(n: NodeRef<'_, '_>) -> &'static str {
    match n.kind() {
        Kind::Bool(_) => "bool",
        Kind::Int(t) if t.parse::<i64>().is_ok() => "int64",
        Kind::Int(_) => "big.Int",
        Kind::Float(t) if float(t).is_ok() => "float64",
        Kind::Float(_) => "big.Float",
        Kind::Bytes(_) => "[]uint8",
        Kind::List(_) => "[]interface {}",
        Kind::Map(_) => "map[string]interface {}",
        _ => "string",
    }
}

/// CUE's `Value.Float64`: `Err` with the decimal for values beyond float64, which go to
/// `big.Float`.
fn float(t: &str) -> Result<f64, ()> {
    let f: f64 = t.parse().map_err(|_| ())?;
    let zero_digits = t
        .split(['e', 'E'])
        .next()
        .is_some_and(|m| m.bytes().all(|c| !c.is_ascii_digit() || c == b'0'));
    if zero_digits {
        Ok(0.0)
    } else if f.is_infinite() || f == 0.0 {
        Err(())
    } else {
        Ok(f)
    }
}

/// `big.Float.Text('g', -1)` of a decimal beyond float64, as `d.ddde±XX`.
// ponytail: assumes the literal's digits survive big.Float's 64-bit mantissa (<= 19 digits).
fn big_float_text(t: &str) -> String {
    let (neg, t) = t.strip_prefix('-').map_or((false, t), |r| (true, r));
    let t = t.strip_prefix('+').unwrap_or(t);
    let (m, e) = t.split_once(['e', 'E']).unwrap_or((t, "0"));
    let mut exp: i64 = e.parse().unwrap_or(0);
    let (int, frac) = m.split_once('.').unwrap_or((m, ""));
    exp += i64::try_from(int.len()).unwrap_or(0);
    let mut digits: String = int.chars().chain(frac.chars()).collect();
    let lead = digits.len() - digits.trim_start_matches('0').len();
    digits.drain(..lead);
    exp -= i64::try_from(lead).unwrap_or(0);
    digits.truncate(digits.trim_end_matches('0').len());
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&digits[..1]);
    if digits.len() > 1 {
        out.push('.');
        out.push_str(&digits[1..]);
    }
    let e = exp - 1;
    let _ = write!(out, "e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    out
}

fn is_bare_key(k: &str) -> bool {
    !k.is_empty()
        && k.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn push_key(out: &mut String, k: &str) {
    if is_bare_key(k) {
        out.push_str(k);
    } else {
        push_string(out, k);
    }
}

fn push_string(out: &mut String, s: &str) {
    if !s.bytes().any(|c| c == b'\'' || c == 0x7f || c < 0x20) {
        out.push('\'');
        out.push_str(s);
        out.push('\'');
        return;
    }
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0'..='\x1f' | '\x7f' => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_scalar(out: &mut String, n: NodeRef<'_, '_>) {
    match n.kind() {
        Kind::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Kind::Int(t) => match t.parse::<i64>() {
            Ok(i) => {
                let _ = write!(out, "{i}");
            }
            // ponytail: big ints are assumed to be decimal literals, as CUE values export.
            Err(_) => push_string(out, t.strip_prefix('+').unwrap_or(t)),
        },
        Kind::Float(t) => match float(t) {
            Ok(f) => {
                let start = out.len();
                let _ = write!(out, "{f}");
                if !out[start..].contains(['.', 'e', 'E']) {
                    out.push_str(".0");
                }
            }
            Err(()) => push_string(out, &big_float_text(t)),
        },
        Kind::Bytes(b) => {
            out.push('[');
            for (i, c) in b.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{c}");
            }
            out.push(']');
        }
        _ => push_string(out, n.as_str().unwrap_or_default()),
    }
}

/// Map entries without nulls, sorted by key.
fn entries<'d, 'a>(n: NodeRef<'d, 'a>) -> Vec<(&'d str, NodeRef<'d, 'a>)> {
    let mut v: Vec<_> = n
        .entries()
        .filter(|(_, v)| !is_nil(*v))
        .map(|(k, v)| (k.as_str().unwrap_or_default(), v))
        .collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    v
}

fn is_array_of_tables(n: NodeRef<'_, '_>) -> bool {
    matches!(n.kind(), Kind::List(_))
        && n.items().len() > 0
        && n.items().all(|i| matches!(i.kind(), Kind::Map(_)))
}

fn is_table(n: NodeRef<'_, '_>) -> bool {
    matches!(n.kind(), Kind::Map(_)) || is_array_of_tables(n)
}

enum Tok<'d, 'a> {
    Val(NodeRef<'d, 'a>),
    Text(&'static str),
    Key(&'d str),
}

/// An inline value, without recursion.
fn push_value(out: &mut String, n: NodeRef<'_, '_>) -> Result<(), Error> {
    let mut stack = vec![Tok::Val(n)];
    while let Some(t) = stack.pop() {
        let v = match t {
            Tok::Text(s) => {
                out.push_str(s);
                continue;
            }
            Tok::Key(k) => {
                push_key(out, k);
                continue;
            }
            Tok::Val(v) => v,
        };
        match v.kind() {
            Kind::Null | Kind::Empty => return Err(fail(v, NIL)),
            Kind::List(_) => {
                out.push('[');
                stack.push(Tok::Text("]"));
                for (i, item) in v.items().enumerate().rev() {
                    stack.push(Tok::Val(item));
                    if i > 0 {
                        stack.push(Tok::Text(", "));
                    }
                }
            }
            Kind::Map(_) => {
                out.push('{');
                stack.push(Tok::Text("}"));
                for (i, (k, item)) in entries(v).into_iter().enumerate().rev() {
                    stack.extend([Tok::Val(item), Tok::Text(" = "), Tok::Key(k)]);
                    if i > 0 {
                        stack.push(Tok::Text(", "));
                    }
                }
            }
            _ => push_scalar(out, v),
        }
    }
    Ok(())
}

struct Table<'d, 'a> {
    node: NodeRef<'d, 'a>,
    path: Vec<&'d str>,
    /// `None` for the root, else whether the header is `[[...]]`.
    array: Option<bool>,
}

pub(crate) fn encode(root: NodeRef<'_, '_>) -> Result<String, Error> {
    match root.kind() {
        Kind::Map(_) => {}
        Kind::Null | Kind::Empty => return Err(fail(root, NIL)),
        _ => {
            return Err(fail(
                root,
                format!("toml: cannot encode a {} as a document root", go_type(root)),
            ));
        }
    }
    let mut out = String::new();
    let mut last_was_header = false;
    let mut stack = vec![Table {
        node: root,
        path: Vec::new(),
        array: None,
    }];
    while let Some(t) = stack.pop() {
        if let Some(array) = t.array {
            if !out.is_empty() && !last_was_header {
                out.push('\n');
            }
            out.push_str(if array { "[[" } else { "[" });
            for (i, k) in t.path.iter().enumerate() {
                if i > 0 {
                    out.push('.');
                }
                push_key(&mut out, k);
            }
            out.push_str(if array { "]]\n" } else { "]\n" });
            last_was_header = true;
        }
        let fields = entries(t.node);
        let mut tables = Vec::new();
        for (k, v) in fields {
            if !is_table(v) {
                push_key(&mut out, k);
                out.push_str(" = ");
                push_value(&mut out, v)?;
                out.push('\n');
                last_was_header = false;
                continue;
            }
            let mut path = t.path.clone();
            path.push(k);
            if matches!(v.kind(), Kind::Map(_)) {
                tables.push(Table {
                    node: v,
                    path,
                    array: Some(false),
                });
            } else {
                tables.extend(v.items().map(|node| Table {
                    node,
                    path: path.clone(),
                    array: Some(true),
                }));
            }
        }
        stack.extend(tables.into_iter().rev());
    }
    Ok(out)
}
