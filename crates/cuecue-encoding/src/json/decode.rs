//! Fast JSON decoder into [`Data`].
//!
//! The parser is iterative (no recursion, so no stack overflow on deep input) and zero-copy for
//! strings without escapes. It only decides *whether* the input is valid; on failure the Go
//! scanner port re-scans the input to produce Go's exact message and offset.

use std::borrow::Cow;

use cuecue_syntax::{FileId, Span};

use super::scanner::{self, Scan, Scanner};
use crate::data::{Builder, Data, Kind, NodeId};
use crate::error::Error;

const MAX_DEPTH: usize = 10_000;

/// Decodes a single JSON value, like `cue` does for `.json` files (`encoding/json.Extract`).
///
/// Duplicate keys are kept; CUE unifies them. A lone UTF-16 surrogate escape is rejected with
/// CUE's `invalid string: unmatched surrogate pair`.
pub fn decode(src: &str, file: FileId) -> Result<Data<'_>, Error> {
    let src = crate::strip_bom(src);
    let mut p = Parser::new(src, file);
    let res = p.value().and_then(|id| {
        p.ws();
        if p.i == p.b.len() { Ok(id) } else { Err(()) }
    });
    match res {
        Ok(id) => p.finish(id),
        Err(()) => Err(syntax_error(src, file)),
    }
}

/// Decodes a stream of whitespace-separated JSON values, like `cue` does for `.jsonl` files
/// and `json.UnmarshalStream`. Each value becomes a document.
pub fn decode_stream(src: &str, file: FileId) -> Result<Data<'_>, Error> {
    let src = crate::strip_bom(src);
    let mut p = Parser::new(src, file);
    let mut prev_end = 0;
    loop {
        p.ws();
        if p.i == p.b.len() {
            break;
        }
        let start = p.i;
        let Ok(id) = p.value() else {
            return Err(stream_error(src, file, start, prev_end));
        };
        // Like Go's Decoder, a value ends where the scanner says it does: `1x` is the value
        // `1` followed by an invalid value.
        // `cue` then parses the value's text as CUE, which rejects byte order marks.
        if let Some(i) = src[start..p.i].find('\u{feff}') {
            // Go's Decoder.extract parses just the raw value. A parser error
            // escapes before patchPos maps its location to the stream.
            let mut err = Error::at(file, start + i, "illegal byte order mark");
            let pos = cuecue_syntax::SourceMap::new(&src[start..p.i]).line_col(to_u32(i));
            err.location = crate::Location::Value(pos);
            return Err(err);
        }
        if let Some(e) = p.surrogate.take() {
            return Err(e);
        }
        p.bld.document(id);
        prev_end = p.i;
    }
    Ok(p.bld.finish())
}

fn syntax_error(src: &str, file: FileId) -> Error {
    match scanner::check_valid(src.as_bytes()).map_err(|e| e.finish(src.as_bytes())) {
        Err(e) if !src.is_empty() => {
            Error::at(file, e.offset - 1, format!("invalid JSON: {}", e.msg))
        }
        Err(e) => Error::at(file, 0, format!("invalid JSON: {}", e.msg)),
        Ok(()) => Error::at(file, 0, "invalid JSON"),
    }
}

/// The error of Go's `json.Decoder.Decode` for the value starting at `start`.
fn stream_error(src: &str, file: FileId, start: usize, prev_end: usize) -> Error {
    let mut s = Scanner::new();
    for &c in &src.as_bytes()[start..] {
        s.bytes += 1;
        match s.step(c) {
            Scan::Error => {
                let e = s.take_err().finish(&src.as_bytes()[start..]);
                return Error::at(
                    file,
                    start + e.offset - 1,
                    format!("invalid JSON: {}", e.msg),
                );
            }
            Scan::End => break,
            _ => {}
        }
    }
    Error::at(file, prev_end, "invalid JSON: unexpected EOF")
}

struct Frame {
    map: bool,
    start: usize,
    mark: usize,
}

struct Parser<'a> {
    src: &'a str,
    b: &'a [u8],
    i: usize,
    file: FileId,
    bld: Builder<'a>,
    scratch: Vec<NodeId>,
    stack: Vec<Frame>,
    surrogate: Option<Error>,
}

type R<T> = Result<T, ()>;

impl<'a> Parser<'a> {
    fn new(src: &'a str, file: FileId) -> Self {
        Self {
            src,
            b: src.as_bytes(),
            i: 0,
            file,
            bld: Builder::new(file),
            scratch: Vec::new(),
            stack: Vec::new(),
            surrogate: None,
        }
    }

    fn finish(mut self, root: NodeId) -> Result<Data<'a>, Error> {
        // `cue` parses valid JSON as CUE too, whose scanner rejects a byte order mark past the
        // start; the error keeps no message of its own.
        if let Some(i) = self.src.get(1..).and_then(|s| s.find('\u{feff}')) {
            return Err(Error::at(self.file, i + 1, "invalid JSON"));
        }
        if let Some(e) = self.surrogate {
            return Err(e);
        }
        self.bld.document(root);
        Ok(self.bld.finish())
    }

    fn ws(&mut self) {
        while self.i < self.b.len() && scanner::is_space(self.b[self.i]) {
            self.i += 1;
        }
    }

    fn peek(&self) -> R<u8> {
        self.b.get(self.i).copied().ok_or(())
    }

    fn span(&self, start: usize) -> Span {
        Span::new(to_u32(start), to_u32(self.i))
    }

    fn open(&mut self, map: bool) -> R<()> {
        if self.stack.len() == MAX_DEPTH {
            return Err(());
        }
        self.stack.push(Frame {
            map,
            start: self.i,
            mark: self.scratch.len(),
        });
        self.i += 1;
        self.ws();
        Ok(())
    }

    fn close(&mut self) -> NodeId {
        self.i += 1;
        let f = self.stack.pop().unwrap_or(Frame {
            map: false,
            start: 0,
            mark: 0,
        });
        let span = self.span(f.start);
        let items = &self.scratch[f.mark..];
        let id = if f.map {
            self.bld.map(items, span)
        } else {
            self.bld.list(items, span)
        };
        self.scratch.truncate(f.mark);
        id
    }

    /// Parses `"key" :` and pushes the key.
    fn key(&mut self) -> R<()> {
        if self.peek()? != b'"' {
            return Err(());
        }
        let k = self.string()?;
        self.scratch.push(k);
        self.ws();
        if self.peek()? != b':' {
            return Err(());
        }
        self.i += 1;
        Ok(())
    }

    /// Parses one complete value, iteratively.
    fn value(&mut self) -> R<NodeId> {
        let base = self.stack.len();
        'value: loop {
            self.ws();
            let mut id = match self.peek()? {
                b'{' => {
                    self.open(true)?;
                    if self.peek()? == b'}' {
                        self.close()
                    } else {
                        self.key()?;
                        continue 'value;
                    }
                }
                b'[' => {
                    self.open(false)?;
                    if self.peek()? == b']' {
                        self.close()
                    } else {
                        continue 'value;
                    }
                }
                b'"' => self.string()?,
                b'-' | b'0'..=b'9' => self.number()?,
                b't' => self.literal("true", Kind::Bool(true))?,
                b'f' => self.literal("false", Kind::Bool(false))?,
                b'n' => self.literal("null", Kind::Null)?,
                _ => return Err(()),
            };
            loop {
                if self.stack.len() == base {
                    return Ok(id);
                }
                self.scratch.push(id);
                self.ws();
                let map = self.stack.last().is_some_and(|f| f.map);
                match (map, self.peek()?) {
                    (_, b',') => {
                        self.i += 1;
                        if map {
                            self.ws();
                            self.key()?;
                        }
                        continue 'value;
                    }
                    (false, b']') | (true, b'}') => id = self.close(),
                    _ => return Err(()),
                }
            }
        }
    }

    fn literal(&mut self, word: &str, kind: Kind<'a>) -> R<NodeId> {
        if !self.b[self.i..].starts_with(word.as_bytes()) {
            return Err(());
        }
        let start = self.i;
        self.i += word.len();
        Ok(self.bld.scalar(kind, self.span(start)))
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> R<NodeId> {
        let start = self.i;
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        match self.peek()? {
            b'0' => self.i += 1,
            b'1'..=b'9' => {
                self.digits();
            }
            _ => return Err(()),
        }
        let mut float = false;
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            float = true;
            if self.digits() == 0 {
                return Err(());
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            float = true;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return Err(());
            }
        }
        let text = Cow::Borrowed(&self.src[start..self.i]);
        let kind = if float {
            Kind::Float(text)
        } else {
            Kind::Int(text)
        };
        Ok(self.bld.scalar(kind, self.span(start)))
    }

    fn string(&mut self) -> R<NodeId> {
        let start = self.i;
        self.i += 1;
        let body = self.i;
        loop {
            match self.peek()? {
                b'"' => {
                    let s = &self.src[body..self.i];
                    self.i += 1;
                    return Ok(self.bld.string(s, self.span(start)));
                }
                b'\\' => break,
                c if c < 0x20 => return Err(()),
                _ => self.i += 1,
            }
        }
        let mut out = String::with_capacity(self.i - body + 16);
        out.push_str(&self.src[body..self.i]);
        loop {
            match self.peek()? {
                b'"' => {
                    self.i += 1;
                    return Ok(self.bld.string(out, self.span(start)));
                }
                b'\\' => {
                    self.i += 1;
                    let c = self.peek()?;
                    self.i += 1;
                    match c {
                        b'"' | b'\\' | b'/' => out.push(char::from(c)),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let r = self.hex4()?;
                            out.push(self.utf16(r, start)?);
                        }
                        _ => return Err(()),
                    }
                }
                c if c < 0x20 => return Err(()),
                _ => {
                    // Copy a run of plain bytes at once; runs end at ASCII bytes, so they
                    // stay on char boundaries.
                    let run = self.i;
                    while self.i < self.b.len()
                        && !matches!(self.b[self.i], b'"' | b'\\' | 0..=0x1f)
                    {
                        self.i += 1;
                    }
                    out.push_str(&self.src[run..self.i]);
                }
            }
        }
    }

    fn hex4(&mut self) -> R<u32> {
        let h = self.b.get(self.i..self.i + 4).ok_or(())?;
        let mut r = 0;
        for &c in h {
            r = r * 16 + char::from(c).to_digit(16).ok_or(())?;
        }
        self.i += 4;
        Ok(r)
    }

    /// Combines a `\u` escape with a following low surrogate escape, if needed.
    fn utf16(&mut self, r: u32, start: usize) -> R<char> {
        if !(0xd800..0xe000).contains(&r) {
            return Ok(char::from_u32(r).unwrap_or('\u{fffd}'));
        }
        if r < 0xdc00 && self.b[self.i..].starts_with(b"\\u") {
            let save = self.i;
            self.i += 2;
            let lo = self.hex4()?;
            if (0xdc00..0xe000).contains(&lo) {
                let c = 0x10000 + ((r - 0xd800) << 10) + (lo - 0xdc00);
                return Ok(char::from_u32(c).unwrap_or('\u{fffd}'));
            }
            self.i = save;
        }
        if self.surrogate.is_none() {
            // CUE reports this when it evaluates the string literal; the position is the
            // first character inside the quotes.
            self.surrogate = Some(Error::at(
                self.file,
                start,
                "invalid string: unmatched surrogate pair",
            ));
        }
        Ok('\u{fffd}')
    }
}

fn to_u32(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Kind;

    #[test]
    fn values_and_spans() {
        let src = r#" {"a": [1, -2.5e3, true, null], "b\n": "x\u00e9\ud83d\ude00", "a": {}} "#;
        let d = decode(src, FileId(0)).unwrap();
        let root = d.root().unwrap();
        assert_eq!(root.span(), Span::new(1, to_u32(src.len()) - 1));
        let e: Vec<_> = root.entries().collect();
        assert_eq!(e.len(), 3);
        assert_eq!(e[1].0.as_str(), Some("b\n"));
        assert_eq!(e[1].1.as_str(), Some("x\u{e9}\u{1f600}"));
        let items: Vec<_> = e[0].1.items().map(|n| n.kind().clone()).collect();
        assert_eq!(
            items,
            [
                Kind::Int("1".into()),
                Kind::Float("-2.5e3".into()),
                Kind::Bool(true),
                Kind::Null
            ]
        );
        assert_eq!(&src[e[0].1.span().start as usize..][..3], "[1,");
        assert!(matches!(e[0].0.as_str(), Some("a")));
        assert!(matches!(&e[0].0.kind(), Kind::String(Cow::Borrowed(_))));
    }

    #[test]
    fn errors() {
        let e = decode("{\"a\":1,\n \"b\": }", FileId(0)).unwrap_err();
        assert_eq!(
            e.message,
            "invalid JSON: invalid character '}' looking for beginning of value"
        );
        assert_eq!(e.span, Some(Span::new(14, 14)));
        let e = decode("", FileId(0)).unwrap_err();
        assert_eq!(e.message, "invalid JSON: unexpected end of JSON input");
        let e = decode(r#"["\ud800"]"#, FileId(0)).unwrap_err();
        assert_eq!(e.message, "invalid string: unmatched surrogate pair");
        assert_eq!(e.span, Some(Span::new(1, 1)));
        let deep = "[".repeat(10_001) + &"]".repeat(10_001);
        let e = decode(&deep, FileId(0)).unwrap_err();
        assert_eq!(e.message, "invalid JSON: exceeded max depth");
        let ok = "[".repeat(10_000) + &"]".repeat(10_000);
        assert!(decode(&ok, FileId(0)).is_ok());
    }

    #[test]
    fn stream() {
        let d = decode_stream("{\"a\":1}\n[2] 3\n", FileId(0)).unwrap();
        assert_eq!(d.documents().len(), 3);
        let e = decode_stream("{} x", FileId(0)).unwrap_err();
        assert_eq!(
            e.message,
            "invalid JSON: invalid character 'x' looking for beginning of value"
        );
        assert_eq!(e.span, Some(Span::new(3, 3)));
        let e = decode_stream("{} [1", FileId(0)).unwrap_err();
        assert_eq!(e.message, "invalid JSON: unexpected EOF");
    }
}
