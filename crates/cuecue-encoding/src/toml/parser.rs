//! A port of the `unstable` parser of go-toml v2.4.3, which CUE v0.18 decodes TOML with.
//!
//! It checks syntax and number shapes but not datetimes, which CUE checks with `time.Format`.
//! Values go into a flat arena and arrays and inline tables are parsed with an explicit
//! stack, so go-toml's nesting limit of 10000 needs no deep recursion.

// Byte offsets named as in go-toml.
#![allow(clippy::many_single_char_names)]

use std::borrow::Cow;

use cuecue_syntax::Span;

use crate::data::{DateTimeKind, Kind};
use crate::json::scanner::is_print;

const MAX_NESTING: usize = 10_000;

#[derive(Debug)]
pub(crate) struct PErr {
    pub(crate) at: usize,
    pub(crate) msg: String,
    /// go-toml moves an empty highlight at the end of the input onto the last byte.
    empty: bool,
}

type R<T> = Result<T, PErr>;

/// An error whose highlight is empty (at `i`).
fn errz<T>(i: usize, msg: impl Into<String>) -> R<T> {
    Err(PErr {
        at: i,
        msg: msg.into(),
        empty: true,
    })
}

fn err<T>(at: usize, msg: impl Into<String>) -> R<T> {
    Err(PErr {
        at,
        msg: msg.into(),
        empty: false,
    })
}

#[derive(Debug)]
pub(crate) struct Key<'a> {
    pub(crate) name: Cow<'a, str>,
    pub(crate) span: Span,
}

/// A value in the arena: children are arena indices.
#[derive(Debug)]
pub(crate) enum PVal<'a> {
    Scalar(Kind<'a>, Span),
    Array(Vec<usize>, Span),
    Inline(Vec<(Vec<Key<'a>>, usize)>, Span),
}

#[derive(Debug)]
pub(crate) enum Expr<'a> {
    /// The value is an index into [`Parser::vals`].
    KeyVal(Vec<Key<'a>>, usize),
    Table(Vec<Key<'a>>),
    ArrayTable(Vec<Key<'a>>),
}

fn span(a: usize, b: usize) -> Span {
    Span::new(
        u32::try_from(a).unwrap_or(u32::MAX),
        u32::try_from(b).unwrap_or(u32::MAX),
    )
}

/// Go's `%#U` of a byte: `U+0041 'A'`.
fn go_u(c: u8) -> String {
    let r = char::from(c);
    if is_print(r) {
        format!("U+{:04X} '{r}'", u32::from(c))
    } else {
        format!("U+{:04X}", u32::from(c))
    }
}

fn is_unquoted_key_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_'
}

fn utf8_len(c: u8) -> usize {
    match c {
        0xf0.. => 4,
        0xe0.. => 3,
        0xc0.. => 2,
        _ => 1,
    }
}

/// An array or inline table being parsed.
struct Frame<'a> {
    id: usize,
    array: bool,
    start: usize,
    after_value: bool,
    keys: Vec<Key<'a>>,
}

pub(crate) struct Parser<'a> {
    src: &'a str,
    b: &'a [u8],
    i: usize,
    done: bool,
    /// The values of the last expression.
    pub(crate) vals: Vec<PVal<'a>>,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            src,
            b: src.as_bytes(),
            i: 0,
            done: false,
            vals: Vec::new(),
        }
    }

    fn at(&self, i: usize) -> u8 {
        self.b.get(i).copied().unwrap_or(0)
    }

    /// go-toml's `highlight1`: empty at the end of the input.
    fn err1<T>(&self, i: usize, msg: impl Into<String>) -> R<T> {
        if i >= self.b.len() {
            errz(i, msg)
        } else {
            err(i, msg)
        }
    }

    /// The next expression, `None` at the end. After an error, keeps returning `None`.
    pub(crate) fn next_expression(&mut self) -> Result<Option<Expr<'a>>, (usize, String)> {
        if self.done {
            return Ok(None);
        }
        self.vals.clear();
        match self.next_inner() {
            Ok(Some(e)) => Ok(Some(e)),
            Ok(None) => {
                self.done = true;
                Ok(None)
            }
            Err(e) => {
                self.done = true;
                let at = if e.empty && e.at >= self.b.len() && !self.b.is_empty() {
                    self.b.len() - 1
                } else {
                    e.at
                };
                Err((at, e.msg))
            }
        }
    }

    fn next_inner(&mut self) -> R<Option<Expr<'a>>> {
        loop {
            let i = self.ws(self.i);
            if i >= self.b.len() {
                self.i = i;
                return Ok(None);
            }
            match self.b[i] {
                b'\n' => self.i = i + 1,
                b'\r' => {
                    if self.at(i + 1) != b'\n' || i + 1 >= self.b.len() {
                        return err(i, format!("expected newline but got {}", go_u(b'\r')));
                    }
                    self.i = i + 2;
                }
                b'#' => {
                    let rest = self.comment(i)?;
                    self.i = self.eol(rest)?;
                }
                b'[' => {
                    let array = self.at(i + 1) == b'[' && i + 1 < self.b.len();
                    let (keys, j) = self.key(self.ws(i + if array { 2 } else { 1 }))?;
                    let e = if array {
                        if self.b.len() < j + 2 || self.b[j] != b']' || self.b[j + 1] != b']' {
                            return self.err1(j, "expected ']]' to close array table name");
                        }
                        self.i = self.finish_line(j + 2)?;
                        Expr::ArrayTable(keys)
                    } else {
                        if self.at(j) != b']' || j >= self.b.len() {
                            return self.err1(j, "expected ']' to close table name");
                        }
                        self.i = self.finish_line(j + 1)?;
                        Expr::Table(keys)
                    };
                    return Ok(Some(e));
                }
                _ => {
                    let (keys, j) = self.key_eq(i)?;
                    let (v, j) = self.value(j)?;
                    self.i = self.finish_line(j)?;
                    return Ok(Some(Expr::KeyVal(keys, v)));
                }
            }
        }
    }

    fn ws(&self, mut i: usize) -> usize {
        while matches!(self.b.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        i
    }

    fn eol(&self, i: usize) -> R<usize> {
        match self.b.get(i) {
            None => Ok(i),
            Some(b'\n') => Ok(i + 1),
            Some(b'\r') if self.at(i + 1) == b'\n' && i + 1 < self.b.len() => Ok(i + 2),
            Some(&c) => err(i, format!("expected newline but got {}", go_u(c))),
        }
    }

    fn finish_line(&self, i: usize) -> R<usize> {
        let mut i = self.ws(i);
        if self.at(i) == b'#' && i < self.b.len() {
            i = self.comment(i)?;
        }
        self.eol(i)
    }

    /// Returns where the comment's line break starts.
    fn comment(&self, i: usize) -> R<usize> {
        let mut j = i + 1;
        while j < self.b.len() {
            match self.b[j] {
                0x20..=0x7e | b'\t' => j += 1,
                b'\n' => return Ok(j),
                b'\r' => {
                    if self.at(j + 1) == b'\n' && j + 1 < self.b.len() {
                        return Ok(j);
                    }
                    return err(j, "carriage returns are not allowed in comments");
                }
                0x80.. => j += utf8_len(self.b[j]),
                _ => return err(j, "control characters are not allowed in comments"),
            }
        }
        Ok(j)
    }

    /// A key, `=` and the whitespace after it: where the value starts.
    fn key_eq(&self, i: usize) -> R<(Vec<Key<'a>>, usize)> {
        let (keys, j) = self.key(i)?;
        if self.at(j) != b'=' || j >= self.b.len() {
            return self.err1(j, "expected '=' after key");
        }
        Ok((keys, self.ws(j + 1)))
    }

    /// A dotted key and the whitespace after it.
    fn key(&self, mut i: usize) -> R<(Vec<Key<'a>>, usize)> {
        let mut keys = Vec::new();
        loop {
            if i >= self.b.len() {
                return errz(i, "expected key but reached end of input");
            }
            let (name, end) = match self.b[i] {
                b'\'' => self.literal_string(i)?,
                b'"' => self.basic_string(i)?,
                _ => {
                    let mut j = i;
                    while j < self.b.len() && is_unquoted_key_char(self.b[j]) {
                        j += 1;
                    }
                    if j == i {
                        return err(
                            i,
                            format!("invalid character at start of key: {}", go_u(self.b[i])),
                        );
                    }
                    (Cow::Borrowed(&self.src[i..j]), j)
                }
            };
            keys.push(Key {
                name,
                span: span(i, end),
            });
            i = self.ws(end);
            if self.at(i) == b'.' && i < self.b.len() {
                i = self.ws(i + 1);
            } else {
                return Ok((keys, i));
            }
        }
    }

    fn push(&mut self, v: PVal<'a>) -> usize {
        self.vals.push(v);
        self.vals.len() - 1
    }

    /// Parses a value into the arena: its index and where it ends.
    #[allow(clippy::too_many_lines)]
    fn value(&mut self, mut i: usize) -> R<(usize, usize)> {
        let mut stack: Vec<Frame<'a>> = Vec::new();
        loop {
            // Parse a value at `i`, or open a container.
            if i >= self.b.len() {
                return errz(i, "expected value, not end of input");
            }
            let c = self.b[i];
            let mut done = if c == b'[' || c == b'{' {
                if stack.len() >= MAX_NESTING {
                    return err(
                        i,
                        format!(
                            "arrays and inline tables are nested more than the maximum of {MAX_NESTING} levels deep"
                        ),
                    );
                }
                let array = c == b'[';
                let v = if array {
                    PVal::Array(Vec::new(), span(i, i))
                } else {
                    PVal::Inline(Vec::new(), span(i, i))
                };
                let id = self.push(v);
                stack.push(Frame {
                    id,
                    array,
                    start: i,
                    after_value: false,
                    keys: Vec::new(),
                });
                i += 1;
                None
            } else {
                let (v, j) = self.scalar(i)?;
                i = j;
                Some(self.push(v))
            };
            // Deliver finished values and run container loops until a value is needed.
            loop {
                if let Some(v) = done.take() {
                    let Some(top) = stack.last_mut() else {
                        return Ok((v, i));
                    };
                    top.after_value = true;
                    let keys = std::mem::take(&mut top.keys);
                    match &mut self.vals[top.id] {
                        PVal::Array(items, _) => items.push(v),
                        PVal::Inline(kvs, _) => kvs.push((keys, v)),
                        PVal::Scalar(..) => {}
                    }
                }
                let Some(top) = stack.last_mut() else {
                    break;
                };
                let (array, after) = (top.array, top.after_value);
                i = self.ws(i);
                if i >= self.b.len() {
                    let what = if array { "array" } else { "inline table" };
                    return errz(i, format!("{what} is incomplete"));
                }
                match self.b[i] {
                    b']' if array => {}
                    b'}' if !array => {}
                    b'\n' => {
                        i += 1;
                        continue;
                    }
                    b'\r' => {
                        if self.at(i + 1) == b'\n' && i + 1 < self.b.len() {
                            i += 2;
                            continue;
                        }
                        return err(i, format!("expected newline but got {}", go_u(b'\r')));
                    }
                    b'#' => {
                        i = self.comment(i)?;
                        continue;
                    }
                    b',' => {
                        if !after {
                            return if array {
                                err(i, format!("expected value but got {}", go_u(b',')))
                            } else {
                                err(i, "unexpected comma in inline table")
                            };
                        }
                        top.after_value = false;
                        i += 1;
                        continue;
                    }
                    _ => {
                        if after {
                            return if array {
                                err(i, "expected ',' or ']' after array value")
                            } else {
                                err(i, "expected ',' or '}' after inline table key-value")
                            };
                        }
                        if !array {
                            let (keys, j) = self.key_eq(i)?;
                            if let Some(top) = stack.last_mut() {
                                top.keys = keys;
                            }
                            i = j;
                        }
                        break; // a value is needed at `i`
                    }
                }
                // The container closes.
                i += 1;
                if let Some(f) = stack.pop() {
                    match &mut self.vals[f.id] {
                        PVal::Array(_, s) | PVal::Inline(_, s) => *s = span(f.start, i),
                        PVal::Scalar(..) => {}
                    }
                    done = Some(f.id);
                }
            }
        }
    }

    fn scalar(&self, i: usize) -> R<(PVal<'a>, usize)> {
        let s = |k, end| Ok((PVal::Scalar(k, span(i, end)), end));
        let c = self.b[i];
        match c {
            b'"' => {
                let (v, end) =
                    if self.at(i + 1) == b'"' && self.at(i + 2) == b'"' && i + 2 < self.b.len() {
                        self.multiline_basic_string(i)?
                    } else {
                        self.basic_string(i)?
                    };
                s(Kind::String(v), end)
            }
            b'\'' => {
                let (v, end) =
                    if self.at(i + 1) == b'\'' && self.at(i + 2) == b'\'' && i + 2 < self.b.len() {
                        self.multiline_literal_string(i)?
                    } else {
                        self.literal_string(i)?
                    };
                s(Kind::String(v), end)
            }
            b't' => s(Kind::Bool(true), self.keyword(i, "true")?),
            b'f' => s(Kind::Bool(false), self.keyword(i, "false")?),
            b'i' | b'n' => {
                let end = self.keyword(i, if c == b'i' { "inf" } else { "nan" })?;
                s(Kind::Float(Cow::Borrowed(&self.src[i..end])), end)
            }
            b'0'..=b'9' if self.datetime_start(i) => Ok(self.datetime(i)),
            b'+' | b'-' | b'0'..=b'9' => self.int_or_float(i),
            _ => err(
                i,
                format!("unexpected character {} at start of value", go_u(c)),
            ),
        }
    }

    fn keyword(&self, i: usize, kw: &str) -> R<usize> {
        if self.b[i..].starts_with(kw.as_bytes()) {
            Ok(i + kw.len())
        } else {
            err(i, format!("expected keyword {kw:?}"))
        }
    }

    fn datetime_start(&self, i: usize) -> bool {
        let b = &self.b[i..];
        (b.len() >= 3 && b[1].is_ascii_digit() && b[2] == b':')
            || (b.len() >= 5
                && b[1].is_ascii_digit()
                && b[2].is_ascii_digit()
                && b[3].is_ascii_digit()
                && b[4] == b'-')
    }

    fn datetime(&self, start: usize) -> (PVal<'a>, usize) {
        let b = &self.b[start..];
        let mut i = 0;
        let mut delim = None;
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_digit() || matches!(c, b':' | b'-' | b'+' | b'.' | b'Z' | b'z') {
                i += 1;
                continue;
            }
            if c == b'T' || c == b't' || (c == b' ' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
            {
                delim.get_or_insert(i);
                i += 1;
                continue;
            }
            break;
        }
        let tok = &b[..i];
        let kind = if tok.get(2) == Some(&b':') {
            DateTimeKind::LocalTime
        } else {
            match delim {
                None => DateTimeKind::LocalDate,
                Some(d) if tok[d + 1..].iter().any(|c| b"Zz+-".contains(c)) => {
                    DateTimeKind::DateTime
                }
                Some(_) => DateTimeKind::LocalDateTime,
            }
        };
        let end = start + i;
        (
            PVal::Scalar(
                Kind::DateTime(Cow::Borrowed(&self.src[start..end]), kind),
                span(start, end),
            ),
            end,
        )
    }

    /// go-toml's `scanDigitsWithUnderscores` from `i`.
    fn digits(&self, mut i: usize, ok: fn(u8) -> bool) -> R<usize> {
        while i < self.b.len() {
            let c = self.b[i];
            if ok(c) {
                i += 1;
            } else if c == b'_' {
                if !ok(self.at(i + 1)) || i + 1 >= self.b.len() {
                    return err(i, "number must have at least one digit between underscores");
                }
                i += 2;
            } else {
                break;
            }
        }
        Ok(i)
    }

    fn int_or_float(&self, start: usize) -> R<(PVal<'a>, usize)> {
        let b = self.b;
        let mut i = start;
        if matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        if i >= b.len() {
            return err(start, "expected number after sign");
        }
        if b[i] == b'i' || b[i] == b'n' {
            let kw = if b[i] == b'i' { "inf" } else { "nan" };
            if !b[i..].starts_with(kw.as_bytes()) {
                return err(i, format!("expected {kw:?}"));
            }
            i += 3;
            return Ok((
                PVal::Scalar(
                    Kind::Float(Cow::Borrowed(&self.src[start..i])),
                    span(start, i),
                ),
                i,
            ));
        }
        if !b[i].is_ascii_digit() {
            return err(i, format!("expected digit but got {}", go_u(b[i])));
        }
        if b[i] == b'0' && matches!(self.at(i + 1), b'x' | b'o' | b'b') && i + 1 < b.len() {
            if i != start {
                return err(start, "sign is not allowed on numbers with a radix prefix");
            }
            let ok: fn(u8) -> bool = match b[i + 1] {
                b'x' => |c| c.is_ascii_hexdigit(),
                b'o' => |c| matches!(c, b'0'..=b'7'),
                _ => |c| matches!(c, b'0' | b'1'),
            };
            i += 2;
            if i >= b.len() || !ok(b[i]) {
                return err(start, "radix prefix must be followed by at least one digit");
            }
            let i = self.digits(i + 1, ok)?;
            return Ok((
                PVal::Scalar(
                    Kind::Int(Cow::Borrowed(&self.src[start..i])),
                    span(start, i),
                ),
                i,
            ));
        }
        let digit: fn(u8) -> bool = |c| c.is_ascii_digit();
        let leading_zero = b[i] == b'0';
        let digits_start = i;
        i = self.digits(i + 1, digit)?;
        if leading_zero && i > digits_start + 1 {
            return err(digits_start, "integers cannot have leading zeroes");
        }
        let mut float = false;
        if self.at(i) == b'.' && i < b.len() {
            i += 1;
            if i >= b.len() || !b[i].is_ascii_digit() {
                return self.err1(i, "decimal point must be followed by a digit");
            }
            i = self.digits(i + 1, digit)?;
            float = true;
        }
        if matches!(self.at(i), b'e' | b'E') && i < b.len() {
            i += 1;
            if matches!(self.at(i), b'+' | b'-') && i < b.len() {
                i += 1;
            }
            if i >= b.len() || !b[i].is_ascii_digit() {
                return self.err1(i, "exponent must contain at least one digit");
            }
            i = self.digits(i + 1, digit)?;
            float = true;
        }
        if i < b.len() && b[i].is_ascii_alphabetic() {
            return err(i, "strings must be quoted");
        }
        let text = Cow::Borrowed(&self.src[start..i]);
        let kind = if float {
            Kind::Float(text)
        } else {
            Kind::Int(text)
        };
        Ok((PVal::Scalar(kind, span(start, i)), i))
    }

    fn literal_string(&self, i: usize) -> R<(Cow<'a, str>, usize)> {
        let mut j = i + 1;
        loop {
            let Some(&c) = self.b.get(j) else {
                return errz(self.b.len(), "unterminated literal string");
            };
            match c {
                b'\'' => return Ok((Cow::Borrowed(&self.src[i + 1..j]), j + 1)),
                0x20..=0x7e | b'\t' => j += 1,
                b'\n' | b'\r' => return err(j, "literal strings cannot have new lines"),
                0x80.. => j += utf8_len(c),
                _ => return err(j, "literal strings cannot have control characters"),
            }
        }
    }

    /// The end of the closing quotes run at `j` (of `n` >= 3 quotes), or the error.
    fn close(&self, j: usize, q: u8, what: &str) -> R<Option<usize>> {
        let mut k = j;
        while self.at(k) == q && k < self.b.len() {
            k += 1;
        }
        let n = k - j;
        if n < 3 {
            return Ok(None);
        }
        if n > 5 {
            return err(j, format!("too many quotes at the end of a {what}"));
        }
        Ok(Some(k))
    }

    fn skip_first_newline(&self, i: usize) -> usize {
        match self.at(i) {
            b'\n' if i < self.b.len() => i + 1,
            b'\r' if self.at(i + 1) == b'\n' && i + 1 < self.b.len() => i + 2,
            _ => i,
        }
    }

    fn multiline_literal_string(&self, i: usize) -> R<(Cow<'a, str>, usize)> {
        let content = self.skip_first_newline(i + 3);
        let mut j = content;
        while j < self.b.len() {
            let c = self.b[j];
            match c {
                b'\'' => {
                    if let Some(end) = self.close(j, b'\'', "multiline literal string")? {
                        return Ok((Cow::Borrowed(&self.src[content..end - 3]), end));
                    }
                    while self.at(j) == b'\'' && j < self.b.len() {
                        j += 1;
                    }
                }
                0x20..=0x7e | b'\t' | b'\n' => j += 1,
                b'\r' => {
                    if self.at(j + 1) == b'\n' && j + 1 < self.b.len() {
                        j += 2;
                    } else {
                        return err(
                            j,
                            "carriage returns must be followed by a newline character",
                        );
                    }
                }
                0x80.. => j += utf8_len(c),
                _ => {
                    return err(
                        j,
                        "multiline literal strings cannot have control characters",
                    );
                }
            }
        }
        errz(
            self.b.len(),
            "multiline literal string not terminated by '''",
        )
    }

    fn basic_string(&self, i: usize) -> R<(Cow<'a, str>, usize)> {
        let mut j = i + 1;
        let mut buf: Option<String> = None;
        loop {
            let Some(&c) = self.b.get(j) else {
                return errz(self.b.len(), "unterminated basic string");
            };
            match c {
                b'"' => {
                    let v = match buf {
                        Some(s) => Cow::Owned(s),
                        None => Cow::Borrowed(&self.src[i + 1..j]),
                    };
                    return Ok((v, j + 1));
                }
                b'\\' => {
                    let s = buf.get_or_insert_with(|| self.src[i + 1..j].to_string());
                    j = self.unescape(s, j)?;
                }
                0x20..=0x7e | b'\t' => {
                    if let Some(s) = &mut buf {
                        s.push(char::from(c));
                    }
                    j += 1;
                }
                b'\n' | b'\r' => return err(j, "basic strings cannot have new lines"),
                0x80.. => {
                    let n = utf8_len(c);
                    if let Some(s) = &mut buf {
                        s.push_str(&self.src[j..j + n]);
                    }
                    j += n;
                }
                _ => return err(j, "basic strings cannot have control characters"),
            }
        }
    }

    /// An escape at the backslash `j`: appends it to `out` and returns what follows.
    fn unescape(&self, out: &mut String, j: usize) -> R<usize> {
        let i = j + 1;
        let Some(&c) = self.b.get(i) else {
            return err(j, "need a character after \\");
        };
        let simple = match c {
            b'"' => '"',
            b'\\' => '\\',
            b'b' => '\x08',
            b'f' => '\x0c',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'e' => '\x1b',
            b'x' | b'u' | b'U' => {
                let n = match c {
                    b'x' => 2,
                    b'u' => 4,
                    _ => 8,
                };
                let from = i + 1;
                if from + n > self.b.len() {
                    return err(j, "unicode escape sequence is too short");
                }
                let mut r: u32 = 0;
                for k in 0..n {
                    let Some(d) = char::from(self.b[from + k]).to_digit(16) else {
                        return err(
                            from + k,
                            "invalid hexadecimal digit in unicode escape sequence",
                        );
                    };
                    r = (r << 4) | d;
                }
                let Some(ch) = char::from_u32(r) else {
                    return err(j, "escape sequence is not a valid unicode code point");
                };
                out.push(ch);
                return Ok(from + n);
            }
            _ => return err(j, format!("invalid escape character {}", go_u(c))),
        };
        out.push(simple);
        Ok(i + 1)
    }

    fn multiline_basic_string(&self, i: usize) -> R<(Cow<'a, str>, usize)> {
        const WHAT: &str = "multiline basic string";
        let content = self.skip_first_newline(i + 3);
        let mut j = content;
        let mut buf: Option<String> = None;
        while j < self.b.len() {
            let c = self.b[j];
            match c {
                b'"' => {
                    if let Some(end) = self.close(j, b'"', WHAT)? {
                        let v = match buf {
                            Some(mut s) => {
                                s.push_str(&self.src[j..end - 3]);
                                Cow::Owned(s)
                            }
                            None => Cow::Borrowed(&self.src[content..end - 3]),
                        };
                        return Ok((v, end));
                    }
                    let from = j;
                    while self.at(j) == b'"' && j < self.b.len() {
                        j += 1;
                    }
                    if let Some(s) = &mut buf {
                        s.push_str(&self.src[from..j]);
                    }
                }
                b'\\' => {
                    let s = buf.get_or_insert_with(|| self.src[content..j].to_string());
                    let k = j + 1;
                    if k >= self.b.len() {
                        return err(j, "need a character after \\");
                    }
                    if matches!(self.b[k], b' ' | b'\t' | b'\n' | b'\r') {
                        // A line-ending backslash trims the break and following whitespace.
                        let mut m = k;
                        while matches!(self.at(m), b' ' | b'\t') && m < self.b.len() {
                            m += 1;
                        }
                        if self.at(m) == b'\r' && m < self.b.len() {
                            m += 1;
                        }
                        if self.at(m) != b'\n' || m >= self.b.len() {
                            return err(j, format!("invalid escape character {}", go_u(self.b[k])));
                        }
                        m += 1;
                        while m < self.b.len() && matches!(self.b[m], b' ' | b'\t' | b'\n' | b'\r')
                        {
                            if self.b[m] == b'\r' {
                                if self.at(m + 1) != b'\n' || m + 1 >= self.b.len() {
                                    break;
                                }
                                m += 1;
                            }
                            m += 1;
                        }
                        j = m;
                        continue;
                    }
                    j = self.unescape(s, j)?;
                }
                0x20..=0x7e | b'\t' | b'\n' => {
                    if let Some(s) = &mut buf {
                        s.push(char::from(c));
                    }
                    j += 1;
                }
                b'\r' => {
                    if self.at(j + 1) == b'\n' && j + 1 < self.b.len() {
                        if let Some(s) = &mut buf {
                            s.push_str("\r\n");
                        }
                        j += 2;
                    } else {
                        return err(
                            j,
                            "carriage returns must be followed by a newline character",
                        );
                    }
                }
                0x80.. => {
                    let n = utf8_len(c);
                    if let Some(s) = &mut buf {
                        s.push_str(&self.src[j..j + n]);
                    }
                    j += n;
                }
                _ => return err(j, "multiline basic strings cannot have control characters"),
            }
        }
        errz(
            self.b.len(),
            "multiline basic string not terminated by \"\"\"",
        )
    }
}
