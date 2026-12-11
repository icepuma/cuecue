//! JSON, as `cue` v0.18.0 reads and writes it.
//!
//! - [`decode`]/[`decode_stream`]: `.json`/`.jsonl` files, `json.Unmarshal`/`UnmarshalStream`.
//! - [`encode`]: `cue export --out json` (indent `"    "`) and `json.Marshal` (no indent). Like
//!   CUE, `<`, `>` and `&` are only escaped on request; U+2028 and U+2029 always are.
//! - [`valid`], [`compact`], [`indent`], [`html_escape`]: Go's byte-level helpers behind CUE's
//!   `json.Valid`, `json.Compact`, `json.Indent` and `json.HTMLEscape`.

mod decode;
pub(crate) mod scanner;

pub use decode::{decode, decode_stream};
pub use scanner::go_quote;

use crate::base64;
use crate::data::{Kind, NodeRef};
use crate::error::Error;
use scanner::{Scan, Scanner};

/// Encodes `node` like Go's `json.Encoder` with `SetIndent("", indent)`, without the trailing
/// newline. An empty `indent` gives `json.Marshal`'s compact form.
///
/// Numbers are written as their literal text, which must already be valid JSON (the evaluator
/// formats them). [`Kind::Empty`] encodes as `null`.
pub fn encode(node: NodeRef<'_, '_>, indent: &str, escape_html: bool) -> String {
    let mut out = String::new();
    let mut e = Enc {
        out: &mut out,
        indent,
        escape_html,
        depth: 0,
    };
    e.value(node);
    out
}

struct Enc<'o, 'i> {
    out: &'o mut String,
    indent: &'i str,
    escape_html: bool,
    depth: usize,
}

impl Enc<'_, '_> {
    fn newline(&mut self) {
        if !self.indent.is_empty() {
            self.out.push('\n');
            for _ in 0..self.depth {
                self.out.push_str(self.indent);
            }
        }
    }

    /// Iterative over containers: a stack of `(container, next child, is_map)`.
    fn value(&mut self, root: NodeRef<'_, '_>) {
        let mut stack = Vec::new();
        let mut next = Some(root);
        loop {
            if let Some(n) = next.take() {
                match n.kind() {
                    Kind::List(_) | Kind::Map(_) => {
                        let map = matches!(n.kind(), Kind::Map(_));
                        let ids = n.child_ids();
                        self.out.push(if map { '{' } else { '[' });
                        if ids.is_empty() {
                            self.out.push(if map { '}' } else { ']' });
                        } else {
                            self.depth += 1;
                            stack.push((n, 0, map));
                        }
                    }
                    k => self.scalar(k),
                }
            }
            let Some((n, i, map)) = stack.last_mut() else {
                return;
            };
            let ids = n.child_ids();
            let step = if *map { 2 } else { 1 };
            if *i >= ids.len() {
                let map = *map;
                stack.pop();
                self.depth -= 1;
                self.newline();
                self.out.push(if map { '}' } else { ']' });
                continue;
            }
            if *i > 0 {
                self.out.push(',');
            }
            let data = n.data();
            let (key, val) = if *map {
                (Some(data.node(ids[*i])), ids[*i + 1])
            } else {
                (None, ids[*i])
            };
            *i += step;
            self.newline();
            if let Some(k) = key {
                self.string(k.as_str().unwrap_or_default());
                self.out.push(':');
                if !self.indent.is_empty() {
                    self.out.push(' ');
                }
            }
            next = Some(data.node(val));
        }
    }

    fn scalar(&mut self, k: &Kind<'_>) {
        match k {
            Kind::Null | Kind::Empty => self.out.push_str("null"),
            Kind::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Kind::Int(t) | Kind::Float(t) => self.out.push_str(t),
            Kind::String(s) | Kind::DateTime(s, _) => self.string(s),
            Kind::Bytes(b) => {
                self.out.push('"');
                base64::encode_into(b, self.out);
                self.out.push('"');
            }
            Kind::List(_) | Kind::Map(_) => {}
        }
    }

    fn string(&mut self, s: &str) {
        write_string(self.out, s, self.escape_html);
    }
}

/// Go's `encodeState.string` (Go 1.22+: `\b` and `\f` get short escapes).
pub(crate) fn write_string(out: &mut String, s: &str, escape_html: bool) {
    out.push('"');
    let mut start = 0;
    for (i, c) in s.char_indices() {
        let esc: Option<&str> = match c {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            '\x08' => Some("\\b"),
            '\x0c' => Some("\\f"),
            '<' if escape_html => Some("\\u003c"),
            '>' if escape_html => Some("\\u003e"),
            '&' if escape_html => Some("\\u0026"),
            '\u{2028}' => Some("\\u2028"),
            '\u{2029}' => Some("\\u2029"),
            c if c < ' ' => None,
            _ => continue,
        };
        out.push_str(&s[start..i]);
        if let Some(e) = esc {
            out.push_str(e);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "\\u{:04x}", c as u32);
        }
        start = i + c.len_utf8();
    }
    out.push_str(&s[start..]);
    out.push('"');
}

/// Go's `json.Valid`.
pub fn valid(src: &[u8]) -> bool {
    scanner::check_valid(src).is_ok()
}

fn scan_error(s: &mut Scanner, src: &[u8]) -> Error {
    let e = s.take_err().finish(src);
    Error::at(crate::FileId::default(), e.offset.saturating_sub(1), e.msg)
}

/// Go's `json.Compact`: drops insignificant whitespace, keeping everything else byte for byte.
pub fn compact(src: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(src.len());
    let mut s = Scanner::new();
    let mut start = 0;
    for (i, &c) in src.iter().enumerate() {
        s.bytes += 1;
        let v = s.step(c);
        if v >= Scan::SkipSpace {
            if v == Scan::Error {
                break;
            }
            out.extend_from_slice(&src[start..i]);
            start = i + 1;
        }
    }
    if s.eof() == Scan::Error {
        return Err(scan_error(&mut s, src));
    }
    out.extend_from_slice(&src[start..]);
    Ok(out)
}

/// Go's `json.Indent`. Leading whitespace is dropped, trailing whitespace kept.
pub fn indent(src: &[u8], prefix: &str, indent: &str) -> Result<Vec<u8>, Error> {
    fn newline(out: &mut Vec<u8>, prefix: &str, indent: &str, depth: usize) {
        out.push(b'\n');
        out.extend_from_slice(prefix.as_bytes());
        for _ in 0..depth {
            out.extend_from_slice(indent.as_bytes());
        }
    }
    let mut out = Vec::with_capacity(src.len() * 2);
    let mut s = Scanner::new();
    let mut need_indent = false;
    let mut depth = 0usize;
    for &c in src {
        s.bytes += 1;
        let v = s.step(c);
        if v == Scan::SkipSpace {
            continue;
        }
        if v == Scan::Error {
            break;
        }
        if need_indent && v != Scan::EndObject && v != Scan::EndArray {
            need_indent = false;
            depth += 1;
            newline(&mut out, prefix, indent, depth);
        }
        if v == Scan::Continue {
            out.push(c);
            continue;
        }
        match c {
            b'{' | b'[' => {
                need_indent = true;
                out.push(c);
            }
            b',' => {
                out.push(c);
                newline(&mut out, prefix, indent, depth);
            }
            b':' => out.extend_from_slice(b": "),
            b'}' | b']' => {
                if need_indent {
                    need_indent = false;
                } else {
                    depth = depth.saturating_sub(1);
                    newline(&mut out, prefix, indent, depth);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    if s.eof() == Scan::Error {
        return Err(scan_error(&mut s, src));
    }
    Ok(out)
}

/// Go's `json.HTMLEscape`: escapes `<`, `>`, `&`, U+2028 and U+2029 inside strings.
pub fn html_escape(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut start = 0;
    for (i, &c) in src.iter().enumerate() {
        if matches!(c, b'<' | b'>' | b'&') {
            out.extend_from_slice(&src[start..i]);
            out.extend_from_slice(format!("\\u00{c:02x}").as_bytes());
            start = i + 1;
        }
        if c == 0xe2 && src.get(i + 1) == Some(&0x80) && matches!(src.get(i + 2), Some(0xa8 | 0xa9))
        {
            out.extend_from_slice(&src[start..i]);
            out.extend_from_slice(format!("\\u202{:x}", src[i + 2] & 0xf).as_bytes());
            start = i + 3;
        }
    }
    out.extend_from_slice(&src[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileId;

    fn roundtrip(src: &str, indent: &str, html: bool) -> String {
        let d = decode(src, FileId(0)).unwrap();
        encode(d.root().unwrap(), indent, html)
    }

    #[test]
    fn encode_forms() {
        let src = r#"{"a":[1,{"b":[]},{}],"s":"<&>\u2028\u0001\b\f\t","n":-1.5e3}"#;
        assert_eq!(
            roundtrip(src, "", false),
            r#"{"a":[1,{"b":[]},{}],"s":"<&>\u2028\u0001\b\f\t","n":-1.5e3}"#
        );
        assert_eq!(
            roundtrip(r#"{"s":"<&>"}"#, "", true),
            r#"{"s":"\u003c\u0026\u003e"}"#
        );
        assert_eq!(
            roundtrip(r#"{"a":[1,[]],"b":{}}"#, "    ", false),
            "{\n    \"a\": [\n        1,\n        []\n    ],\n    \"b\": {}\n}"
        );
    }

    #[test]
    fn helpers() {
        assert!(valid(b" [1] "));
        assert!(!valid(b"[1,]"));
        assert_eq!(
            compact(b" { \"a\" : [ 1 , \" x \" ] } ").unwrap(),
            br#"{"a":[1," x "]}"#
        );
        assert_eq!(
            indent(b" {\"a\":[1,[ ]],\"b\":{}} \n", ">", "\t").unwrap(),
            b"{\n>\t\"a\": [\n>\t\t1,\n>\t\t[]\n>\t],\n>\t\"b\": {}\n>} \n"
        );
        let e = indent(b"[1,", "", " ").unwrap_err();
        assert_eq!(e.message, "unexpected end of JSON input");
        assert_eq!(
            html_escape("\"<a>&\u{2028}\"".as_bytes()),
            br#""\u003ca\u003e\u0026\u2028""#
        );
    }
}
