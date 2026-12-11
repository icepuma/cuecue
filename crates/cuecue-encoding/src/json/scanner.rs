//! A port of Go's `encoding/json` scanner state machine (Go 1.24).
//!
//! It is the source of truth for JSON syntax errors: their messages and offsets. The fast
//! decoder only runs it after it has found an error, and `Compact`/`Indent` drive it directly.

/// Result of one [`Scanner::step`], ordered like Go's `scan*` constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Scan {
    Continue,
    BeginLiteral,
    BeginObject,
    ObjectKey,
    ObjectValue,
    EndObject,
    BeginArray,
    ArrayValue,
    EndArray,
    SkipSpace,
    End,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parse {
    ObjectKey,
    ObjectValue,
    ArrayValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    BeginValue,
    BeginValueOrEmpty,
    BeginStringOrEmpty,
    BeginString,
    EndValue,
    EndTop,
    InString,
    InStringEsc,
    InStringEscU(u8),
    Neg,
    One,
    Zero,
    Dot,
    Dot0,
    E,
    ESign,
    E0,
    Literal(&'static [u8], &'static str),
    Error,
}

const MAX_NESTING_DEPTH: usize = 10_000;

/// A Go `*json.SyntaxError`: message and `Offset` (bytes read when the error was found).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyntaxError {
    pub(crate) msg: String,
    pub(crate) offset: usize,
    /// The message is the context after `invalid character 'c'`, filled in by [`Self::finish`].
    invalid_char: bool,
    /// For an invalid escape sequence: the offset of its backslash.
    escape: Option<usize>,
}

impl SyntaxError {
    fn plain(msg: &str, offset: usize) -> Self {
        Self {
            msg: msg.into(),
            offset,
            invalid_char: false,
            escape: None,
        }
    }

    /// Renders an invalid-character error like Go 1.27's `encoding/json`, which is built on
    /// `jsontext`: the character is the whole UTF-8 rune at the error, quoted with
    /// `strconv.QuoteRune`, and `Offset` points just past it. `src` starts where scanning did.
    pub(crate) fn finish(mut self, src: &[u8]) -> Self {
        if let Some(start) = self.escape.take() {
            let rest = src.get(start..).unwrap_or_default();
            let len = if rest.get(1) == Some(&b'u') { 6 } else { 2 }.min(rest.len());
            let what = String::from_utf8_lossy(&rest[..len]);
            let q = if what.chars().count() == 1 {
                quote_rune(what.chars().next().unwrap_or_default())
            } else if what
                .chars()
                .any(|c| c == '`' || c == '\u{fffd}' || c.is_whitespace() || !is_print(c))
            {
                format!("{what:?}")
            } else {
                format!("`{what}`")
            };
            self.msg = format!("invalid escape sequence {q} in string");
            self.offset = start + len;
            return self;
        }
        if !self.invalid_char {
            return self;
        }
        let i = self.offset.saturating_sub(1);
        let rest = src.get(i..).unwrap_or_default();
        let n = rest.len().min(4);
        let (q, len) = match (1..=n).find_map(|k| std::str::from_utf8(&rest[..k]).ok()) {
            Some(s) => match s.chars().next() {
                Some(c) => (quote_rune(c), s.len()),
                None => ("''".into(), 1),
            },
            None => (format!("'\\x{:x}'", rest.first().copied().unwrap_or(0)), 1),
        };
        self.msg = format!("invalid character {q} {}", self.msg);
        self.offset = i + len;
        self.invalid_char = false;
        self
    }
}

#[derive(Debug)]
pub(crate) struct Scanner {
    state: State,
    parse: Vec<Parse>,
    pub(crate) err: Option<SyntaxError>,
    pub(crate) bytes: usize,
    esc_start: usize,
}

pub(crate) fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

/// Go's `checkValid`.
pub(crate) fn check_valid(src: &[u8]) -> Result<(), SyntaxError> {
    let mut s = Scanner::new();
    for &c in src {
        s.bytes += 1;
        if s.step(c) == Scan::Error {
            return Err(s.take_err());
        }
    }
    if s.eof() == Scan::Error {
        return Err(s.take_err());
    }
    Ok(())
}

impl Scanner {
    pub(crate) fn new() -> Self {
        Self {
            state: State::BeginValue,
            parse: Vec::new(),
            err: None,
            bytes: 0,
            esc_start: 0,
        }
    }

    pub(crate) fn take_err(&mut self) -> SyntaxError {
        self.err
            .take()
            .unwrap_or_else(|| SyntaxError::plain("unexpected end of JSON input", self.bytes))
    }

    /// Go's `scanner.eof`.
    pub(crate) fn eof(&mut self) -> Scan {
        if self.err.is_some() {
            return Scan::Error;
        }
        if self.state == State::EndTop {
            return Scan::End;
        }
        // Go 1.27 (jsontext) reports any token cut short as an unexpected end.
        if !matches!(
            self.state,
            State::Literal(..)
                | State::Neg
                | State::Dot
                | State::E
                | State::ESign
                | State::InString
                | State::InStringEsc
                | State::InStringEscU(_)
        ) {
            self.step(b' ');
        }
        if self.state == State::EndTop {
            return Scan::End;
        }
        if self.err.is_none() {
            self.err = Some(SyntaxError::plain(
                "unexpected end of JSON input",
                self.bytes,
            ));
        }
        Scan::Error
    }

    fn error(&mut self, c: u8, context: &str) -> Scan {
        self.state = State::Error;
        let _ = c;
        self.err = Some(SyntaxError {
            msg: context.into(),
            offset: self.bytes,
            invalid_char: true,
            escape: None,
        });
        Scan::Error
    }

    fn escape_error(&mut self) -> Scan {
        self.state = State::Error;
        self.err = Some(SyntaxError {
            msg: String::new(),
            offset: self.bytes,
            invalid_char: false,
            escape: Some(self.esc_start),
        });
        Scan::Error
    }

    fn push(&mut self, p: Parse, ok: Scan) -> Scan {
        self.parse.push(p);
        if self.parse.len() <= MAX_NESTING_DEPTH {
            return ok;
        }
        self.state = State::Error;
        self.err = Some(SyntaxError::plain("exceeded max depth", self.bytes));
        Scan::Error
    }

    fn pop(&mut self) {
        self.parse.pop();
        if self.parse.is_empty() {
            self.state = State::EndTop;
        } else {
            self.state = State::EndValue;
        }
    }

    #[allow(clippy::too_many_lines)] // one arm per Go state function
    pub(crate) fn step(&mut self, c: u8) -> Scan {
        match self.state {
            State::BeginValueOrEmpty => {
                if is_space(c) {
                    return Scan::SkipSpace;
                }
                if c == b']' {
                    return self.end_value(c);
                }
                self.begin_value(c)
            }
            State::BeginValue => self.begin_value(c),
            State::BeginStringOrEmpty => {
                if is_space(c) {
                    return Scan::SkipSpace;
                }
                if c == b'}' {
                    if let Some(p) = self.parse.last_mut() {
                        *p = Parse::ObjectValue;
                    }
                    return self.end_value(c);
                }
                self.begin_string(c)
            }
            State::BeginString => self.begin_string(c),
            State::EndValue => self.end_value(c),
            State::EndTop => {
                if !is_space(c) {
                    self.error(c, "after top-level value");
                }
                Scan::End
            }
            State::InString => {
                if c == b'"' {
                    self.state = State::EndValue;
                    Scan::Continue
                } else if c == b'\\' {
                    self.state = State::InStringEsc;
                    self.esc_start = self.bytes - 1;
                    Scan::Continue
                } else if c < 0x20 {
                    self.error(c, "in string")
                } else {
                    Scan::Continue
                }
            }
            State::InStringEsc => match c {
                b'b' | b'f' | b'n' | b'r' | b't' | b'\\' | b'/' | b'"' => {
                    self.state = State::InString;
                    Scan::Continue
                }
                b'u' => {
                    self.state = State::InStringEscU(0);
                    Scan::Continue
                }
                _ => self.escape_error(),
            },
            State::InStringEscU(n) => {
                if c.is_ascii_hexdigit() {
                    self.state = if n == 3 {
                        State::InString
                    } else {
                        State::InStringEscU(n + 1)
                    };
                    Scan::Continue
                } else {
                    self.escape_error()
                }
            }
            State::Neg => match c {
                b'0' => {
                    self.state = State::Zero;
                    Scan::Continue
                }
                b'1'..=b'9' => {
                    self.state = State::One;
                    Scan::Continue
                }
                _ => self.error(c, "in numeric literal"),
            },
            State::One => {
                if c.is_ascii_digit() {
                    Scan::Continue
                } else {
                    self.zero(c)
                }
            }
            State::Zero => self.zero(c),
            State::Dot => {
                if c.is_ascii_digit() {
                    self.state = State::Dot0;
                    Scan::Continue
                } else {
                    self.error(c, "in numeric literal")
                }
            }
            State::Dot0 => {
                if c.is_ascii_digit() {
                    Scan::Continue
                } else if c == b'e' || c == b'E' {
                    self.state = State::E;
                    Scan::Continue
                } else {
                    self.end_value(c)
                }
            }
            State::E => {
                if c == b'+' || c == b'-' {
                    self.state = State::ESign;
                    Scan::Continue
                } else {
                    self.e_sign(c)
                }
            }
            State::ESign => self.e_sign(c),
            State::E0 => {
                if c.is_ascii_digit() {
                    Scan::Continue
                } else {
                    self.end_value(c)
                }
            }
            State::Literal(rest, ctx) => {
                if rest.first() == Some(&c) {
                    self.state = if rest.len() == 1 {
                        State::EndValue
                    } else {
                        State::Literal(&rest[1..], ctx)
                    };
                    Scan::Continue
                } else {
                    let ctx = format!(
                        "in literal {ctx} (expecting {})",
                        quote_rune(char::from(rest[0]))
                    );
                    self.error(c, &ctx)
                }
            }
            State::Error => Scan::Error,
        }
    }

    fn begin_value(&mut self, c: u8) -> Scan {
        if is_space(c) {
            return Scan::SkipSpace;
        }
        match c {
            b'{' => {
                self.state = State::BeginStringOrEmpty;
                self.push(Parse::ObjectKey, Scan::BeginObject)
            }
            b'[' => {
                self.state = State::BeginValueOrEmpty;
                self.push(Parse::ArrayValue, Scan::BeginArray)
            }
            b'"' => {
                self.state = State::InString;
                Scan::BeginLiteral
            }
            b'-' => {
                self.state = State::Neg;
                Scan::BeginLiteral
            }
            b'0' => {
                self.state = State::Zero;
                Scan::BeginLiteral
            }
            b't' => {
                self.state = State::Literal(b"rue", "true");
                Scan::BeginLiteral
            }
            b'f' => {
                self.state = State::Literal(b"alse", "false");
                Scan::BeginLiteral
            }
            b'n' => {
                self.state = State::Literal(b"ull", "null");
                Scan::BeginLiteral
            }
            b'1'..=b'9' => {
                self.state = State::One;
                Scan::BeginLiteral
            }
            _ => self.error(c, "looking for beginning of value"),
        }
    }

    fn begin_string(&mut self, c: u8) -> Scan {
        if is_space(c) {
            return Scan::SkipSpace;
        }
        if c == b'"' {
            self.state = State::InString;
            return Scan::BeginLiteral;
        }
        self.error(c, "looking for beginning of object key string")
    }

    fn end_value(&mut self, c: u8) -> Scan {
        let Some(&ps) = self.parse.last() else {
            self.state = State::EndTop;
            return self.step(c);
        };
        if is_space(c) {
            self.state = State::EndValue;
            return Scan::SkipSpace;
        }
        match ps {
            Parse::ObjectKey => {
                if c == b':' {
                    if let Some(p) = self.parse.last_mut() {
                        *p = Parse::ObjectValue;
                    }
                    self.state = State::BeginValue;
                    return Scan::ObjectKey;
                }
                self.error(c, "after object key")
            }
            Parse::ObjectValue => {
                if c == b',' {
                    if let Some(p) = self.parse.last_mut() {
                        *p = Parse::ObjectKey;
                    }
                    self.state = State::BeginString;
                    return Scan::ObjectValue;
                }
                if c == b'}' {
                    self.pop();
                    return Scan::EndObject;
                }
                self.error(c, "after object key:value pair")
            }
            Parse::ArrayValue => {
                if c == b',' {
                    self.state = State::BeginValue;
                    return Scan::ArrayValue;
                }
                if c == b']' {
                    self.pop();
                    return Scan::EndArray;
                }
                self.error(c, "after array element")
            }
        }
    }

    fn zero(&mut self, c: u8) -> Scan {
        if c == b'.' {
            self.state = State::Dot;
            return Scan::Continue;
        }
        if c == b'e' || c == b'E' {
            self.state = State::E;
            return Scan::Continue;
        }
        self.end_value(c)
    }

    fn e_sign(&mut self, c: u8) -> Scan {
        if c.is_ascii_digit() {
            self.state = State::E0;
            return Scan::Continue;
        }
        self.error(c, "in numeric literal")
    }
}

/// Approximates Go's `unicode.IsPrint` (exact for ASCII and Latin-1).
pub(crate) fn is_print(c: char) -> bool {
    c == ' '
        || !(c.is_control()
            || c.is_whitespace()
            || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}')
            || (0xe000..0xf900).contains(&(c as u32))
            || (c as u32) >= 0xf0000)
}

/// Go's `strconv.QuoteRune`.
fn quote_rune(c: char) -> String {
    let mut buf = [0; 4];
    quote_with(c.encode_utf8(&mut buf), '\'')
}

/// Go's `strconv.Quote` (`%q`).
pub(crate) fn go_quote(s: &str) -> String {
    quote_with(s, '"')
}

fn quote_with(s: &str, q: char) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(s.len() + 2);
    out.push(q);
    for c in s.chars() {
        match c {
            '\x07' => out.push_str(r"\a"),
            '\x08' => out.push_str(r"\b"),
            '\x0c' => out.push_str(r"\f"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            '\x0b' => out.push_str(r"\v"),
            '\\' => out.push_str(r"\\"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if is_print(c) => out.push(c),
            c if (c as u32) < 0x80 => {
                let _ = write!(out, r"\x{:02x}", c as u32);
            }
            c if (c as u32) < 0x10000 => {
                let _ = write!(out, r"\u{:04x}", c as u32);
            }
            c => {
                let _ = write!(out, r"\U{:08x}", c as u32);
            }
        }
    }
    out.push(q);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(s: &str) -> (String, usize) {
        let e = check_valid(s.as_bytes()).unwrap_err().finish(s.as_bytes());
        (e.msg, e.offset)
    }

    #[test]
    fn messages() {
        assert!(check_valid(b" {\"a\": [1, -2.5e+3, true, null, \"\\u00e9\"]} ").is_ok());
        assert_eq!(
            err("{\"a\":1,\n \"b\": }"),
            (
                "invalid character '}' looking for beginning of value".into(),
                15
            )
        );
        assert_eq!(err(""), ("unexpected end of JSON input".into(), 0));
        assert_eq!(err("tru").0, "unexpected end of JSON input");
        assert_eq!(
            err(r#""\u12g4""#).0,
            "invalid escape sequence `\\u12g4` in string"
        );
        assert_eq!(
            err("tru "),
            (
                "invalid character ' ' in literal true (expecting 'e')".into(),
                4
            )
        );
        assert_eq!(
            err("{} x"),
            ("invalid character 'x' after top-level value".into(), 4)
        );
        assert_eq!(
            err("\"\u{1}\""),
            ("invalid character '\\x01' in string".into(), 2)
        );
        assert_eq!(err("[01]").0, "invalid character '1' after array element");
        assert_eq!(
            err("'").0,
            r"invalid character '\'' looking for beginning of value"
        );
        assert_eq!(
            err("\u{e9}").0,
            "invalid character '\u{e9}' looking for beginning of value"
        );
        let deep = "[".repeat(10_001);
        assert_eq!(err(&deep), ("exceeded max depth".into(), 10_001));
    }
}
