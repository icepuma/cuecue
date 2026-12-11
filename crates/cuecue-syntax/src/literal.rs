//! On-demand decoding of string and bytes literals, a port of `cuelang.org/go/cue/literal`.
//!
//! The parser keeps literals as spans; callers decode what they use.

mod print_tables;

use crate::Span;
use std::fmt;

/// A decoded string (`"..."`) or bytes (`'...'`) literal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unquoted {
    Str(String),
    Bytes(Vec<u8>),
}

impl Unquoted {
    /// The string value; `Err(self)` for bytes.
    pub fn into_string(self) -> Result<String, Self> {
        match self {
            Self::Str(s) => Ok(s),
            b @ Self::Bytes(_) => Err(b),
        }
    }
}

/// Why a literal could not be decoded (mirrors `cue`'s messages).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LiteralError {
    Syntax,
    MissingOpeningNewline,
    MissingClosingNewline,
    UnmatchedQuote,
    Surrogate,
    EscapedLastNewline,
    Whitespace { expected: String, actual: String },
}

impl fmt::Display for LiteralError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax => f.write_str("invalid syntax"),
            Self::MissingOpeningNewline => f.write_str(
                "invalid string: opening quote of multiline string must be followed by newline",
            ),
            Self::MissingClosingNewline => f.write_str(
                "invalid string: closing quote of multiline string must follow a newline",
            ),
            Self::UnmatchedQuote => f.write_str("invalid string: unmatched quote"),
            Self::Surrogate => f.write_str("unmatched surrogate pair"),
            Self::EscapedLastNewline => {
                f.write_str("last newline of multiline string cannot be escaped")
            }
            Self::Whitespace { expected, actual } => write!(
                f,
                "invalid string: non-matching whitespace for multiline string (expected {expected:?}, got {actual:?})"
            ),
        }
    }
}

impl std::error::Error for LiteralError {}

/// Quote style of a literal.
#[derive(Clone, Copy, Debug)]
struct Quote<'a> {
    whitespace: &'a str,
    num_hash: usize,
    multiline: bool,
    ch: u8,
    num_char: usize,
}

/// Go's `ParseQuotes`: returns the quote info and the prefix length of `start`.
fn parse_quotes<'a>(start: &str, end: &'a str) -> Result<(Quote<'a>, usize), LiteralError> {
    let sb = start.as_bytes();
    let num_hash = sb.iter().take_while(|&&b| b == b'#').count();
    let s = &sb[num_hash..];
    let Some(&ch) = s.first() else {
        return Err(LiteralError::Syntax);
    };
    if ch != b'"' && ch != b'\'' {
        return Err(LiteralError::Syntax);
    }
    let mut q = Quote {
        whitespace: "",
        num_hash,
        multiline: false,
        ch,
        num_char: 1,
    };
    let mut n_start;
    if s.len() > 3 && s[1] == ch && s[2] == ch && s[3] != b'#' {
        let quote_len = match s[3] {
            b'\n' => 3 + num_hash,
            b'\r' if s.get(4) == Some(&b'\n') => 4 + num_hash,
            _ => return Err(LiteralError::MissingOpeningNewline),
        };
        q.multiline = true;
        q.num_char = 3;
        n_start = quote_len + 1;
    } else {
        n_start = 1 + num_hash;
    }
    let quote = &sb[..q.num_char + num_hash];
    let eb = end.as_bytes();
    for (i, &c) in quote.iter().enumerate() {
        if i >= eb.len() || c != eb[eb.len() - i - 1] {
            return Err(LiteralError::UnmatchedQuote);
        }
    }
    if q.multiline {
        let close = end.len() - quote.len();
        let mut i = close;
        let mut has_newline = false;
        while let Some(c) = end[..i].chars().next_back() {
            if c == '\n' || !c.is_whitespace() {
                has_newline = c == '\n';
                break;
            }
            i -= c.len_utf8();
        }
        if !has_newline {
            return Err(LiteralError::MissingClosingNewline);
        }
        q.whitespace = &end[i..close];
        if start.len() > n_start && sb[n_start] != b'\n' {
            let rest = &start[n_start..];
            if !rest.starts_with(q.whitespace) {
                return Err(ws_error(q.whitespace, rest));
            }
            n_start += q.whitespace.len();
        }
    }
    Ok((q, n_start))
}

fn ws_error(expected: &str, rest: &str) -> LiteralError {
    let line = rest.split('\n').next().unwrap_or("");
    let actual = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
    LiteralError::Whitespace {
        expected: expected.to_owned(),
        actual: actual.to_owned(),
    }
}

/// Decodes a complete string or bytes literal such as `"a\n"`, `'\xff'` or `#"raw"#`.
pub fn unquote(lit: &str) -> Result<Unquoted, LiteralError> {
    let (q, n) = parse_quotes(lit, lit)?;
    let body = lit.get(n..).ok_or(LiteralError::Syntax)?;
    finish(&q, unquote_body(&q, body)?)
}

/// Decodes the literal segments of an interpolation (`segments` as stored in
/// [`crate::ExprKind::Interpolation`]); returns one value per segment.
pub fn unquote_interpolation(src: &str, segments: &[Span]) -> Result<Vec<Unquoted>, LiteralError> {
    let (Some(first), Some(last)) = (segments.first(), segments.last()) else {
        return Err(LiteralError::Syntax);
    };
    let (q, mut prefix) = parse_quotes(first.text(src), last.text(src))?;
    let mut out = Vec::with_capacity(segments.len());
    for (i, seg) in segments.iter().enumerate() {
        let s = seg.text(src);
        if i > 0 && !s.starts_with(')') {
            return Err(LiteralError::Syntax);
        }
        let body = s.get(prefix..).ok_or(LiteralError::Syntax)?;
        out.push(finish(&q, unquote_body(&q, body)?)?);
        prefix = 1;
    }
    Ok(out)
}

fn finish(q: &Quote<'_>, b: Vec<u8>) -> Result<Unquoted, LiteralError> {
    if q.ch == b'"' {
        String::from_utf8(b)
            .map(Unquoted::Str)
            .map_err(|_| LiteralError::Syntax)
    } else {
        Ok(Unquoted::Bytes(b))
    }
}

enum Ch {
    Byte(u8),
    Char(u32),
    TerminatedByQuote,
    TerminatedByExpr,
    EscapedNewline,
}

fn has_closing_delim_prefix(s: &[u8], q: &Quote<'_>) -> bool {
    s.len() >= q.num_char + q.num_hash
        && s[..q.num_char].iter().all(|&c| c == q.ch)
        && s[q.num_char..q.num_char + q.num_hash]
            .iter()
            .all(|&c| c == b'#')
}

fn skip_ws_after_newline<'s>(s: &'s str, q: &Quote<'_>) -> Result<&'s str, LiteralError> {
    if q.multiline {
        if let Some(r) = s.strip_prefix(q.whitespace) {
            return Ok(r);
        }
        if s.starts_with('\n') || s.starts_with("\r\n") {
            return Ok(s);
        }
    }
    Err(ws_error(q.whitespace, s))
}

/// Go's `QuoteInfo.Unquote` on the text after the opening delimiter.
fn unquote_body(q: &Quote<'_>, mut s: &str) -> Result<Vec<u8>, LiteralError> {
    let delim = q.num_char + q.num_hash;
    if !q.multiline && s.contains('\n') {
        return Err(LiteralError::Syntax);
    }
    let mut buf = Vec::with_capacity(s.len());
    if q.multiline && has_closing_delim_prefix(s.as_bytes(), q) && s.len() > delim {
        return Err(LiteralError::Syntax);
    }
    let mut strip_nl = false;
    let mut was_escaped_newline = false;
    while let Some(&b) = s.as_bytes().first() {
        match b {
            b'\r' => {
                s = &s[1..];
                was_escaped_newline = false;
                continue;
            }
            b'\n' => {
                s = skip_ws_after_newline(&s[1..], q)?;
                if q.multiline && has_closing_delim_prefix(s.as_bytes(), q) && s.len() > delim {
                    return Err(LiteralError::Syntax);
                }
                strip_nl = true;
                was_escaped_newline = false;
                buf.push(b'\n');
                continue;
            }
            _ => {}
        }
        let (mut c, mut rest) = unquote_char(s, q)?;
        if let Ch::Char(hi) = c
            && (0xD800..0xE000).contains(&hi)
        {
            if hi >= 0xDC00 {
                return Err(LiteralError::Surrogate);
            }
            let (lo, r) = unquote_char(rest, q)?;
            let Ch::Char(lo) = lo else {
                return Err(LiteralError::Surrogate);
            };
            if !(0xDC00..0xE000).contains(&lo) {
                return Err(LiteralError::Surrogate);
            }
            c = Ch::Char(0x10000 + (hi - 0xD800) * 0x400 + (lo - 0xDC00));
            rest = r;
        }
        s = rest;
        match c {
            Ch::EscapedNewline => {
                s = skip_ws_after_newline(s, q)?;
                was_escaped_newline = true;
                continue;
            }
            Ch::TerminatedByQuote => {
                if was_escaped_newline {
                    return Err(LiteralError::EscapedLastNewline);
                }
                if strip_nl {
                    buf.pop();
                }
                return Ok(buf);
            }
            Ch::TerminatedByExpr => return Ok(buf),
            Ch::Byte(b) => buf.push(b),
            Ch::Char(c) => {
                let c = char::from_u32(c).ok_or(LiteralError::Syntax)?;
                let mut tmp = [0u8; 4];
                buf.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
            }
        }
        strip_nl = false;
        was_escaped_newline = false;
    }
    Err(LiteralError::UnmatchedQuote)
}

#[allow(clippy::many_single_char_names, clippy::too_many_lines)] // mirrors Go's unquoteChar
fn unquote_char<'s>(s: &'s str, q: &Quote<'_>) -> Result<(Ch, &'s str), LiteralError> {
    let sb = s.as_bytes();
    let Some(&c) = sb.first() else {
        return Err(LiteralError::Syntax);
    };
    if c == q.ch {
        let quote_char = Ok((Ch::Byte(c), &s[1..]));
        if (1..q.num_char).any(|i| sb.get(i) != Some(&q.ch))
            || (0..q.num_hash).any(|i| sb.get(i + q.num_char) != Some(&b'#'))
        {
            return quote_char;
        }
        let ln = q.num_char + q.num_hash;
        if s.len() != ln {
            if q.num_char == 3 {
                return quote_char;
            }
            return Err(LiteralError::Syntax);
        }
        return Ok((Ch::TerminatedByQuote, ""));
    }
    if c >= 0x80 {
        let ch = s.chars().next().ok_or(LiteralError::Syntax)?;
        return Ok((Ch::Char(ch as u32), &s[ch.len_utf8()..]));
    }
    if c != b'\\' {
        if c == 0 {
            return Err(LiteralError::Syntax);
        }
        return Ok((Ch::Byte(c), &s[1..]));
    }
    if sb.len() <= 1 + q.num_hash || (1..=q.num_hash).any(|i| sb[i] != b'#') {
        return Ok((Ch::Byte(b'\\'), &s[1..]));
    }
    let e = sb[1 + q.num_hash];
    if !e.is_ascii() {
        return Err(LiteralError::Syntax);
    }
    let s = &s[2 + q.num_hash..];
    let v = match e {
        b'a' => Ch::Byte(7),
        b'b' => Ch::Byte(8),
        b'f' => Ch::Byte(12),
        b'n' => Ch::Byte(b'\n'),
        b'r' => Ch::Byte(b'\r'),
        b't' => Ch::Byte(b'\t'),
        b'v' => Ch::Byte(11),
        b'/' => Ch::Byte(b'/'),
        b'\\' => Ch::Byte(b'\\'),
        b'x' | b'u' | b'U' => {
            let n = match e {
                b'x' => 2,
                b'u' => 4,
                _ => 8,
            };
            let digits = s.get(..n).ok_or(LiteralError::Syntax)?;
            let v = u32::from_str_radix(digits, 16).map_err(|_| LiteralError::Syntax)?;
            if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(LiteralError::Syntax);
            }
            let rest = &s[n..];
            if e == b'x' {
                if q.ch == b'"' {
                    return Err(LiteralError::Syntax);
                }
                #[allow(clippy::cast_possible_truncation)]
                return Ok((Ch::Byte(v as u8), rest));
            }
            if v > 0x0010_FFFF {
                return Err(LiteralError::Syntax);
            }
            return Ok((Ch::Char(v), rest));
        }
        b'0'..=b'7' => {
            if q.ch == b'"' {
                return Err(LiteralError::Syntax);
            }
            let d = s.get(..2).ok_or(LiteralError::Syntax)?;
            if !d.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
                return Err(LiteralError::Syntax);
            }
            let v = u32::from(e - b'0') * 64 + u32::from_str_radix(d, 8).unwrap_or(0);
            let b = u8::try_from(v).map_err(|_| LiteralError::Syntax)?;
            return Ok((Ch::Byte(b), &s[2..]));
        }
        b'\'' | b'"' => {
            if e != q.ch {
                return Err(LiteralError::Syntax);
            }
            Ch::Byte(e)
        }
        b'(' => {
            if !s.is_empty() {
                return Err(LiteralError::Syntax);
            }
            Ch::TerminatedByExpr
        }
        b'\r' => {
            let rest = s.strip_prefix('\n').ok_or(LiteralError::Syntax)?;
            return Ok((Ch::EscapedNewline, rest));
        }
        b'\n' => Ch::EscapedNewline,
        _ => return Err(LiteralError::Syntax),
    };
    Ok((v, s))
}

/// Go's `ast.IsValidIdent`: whether `ident` can be written as an identifier.
pub fn is_valid_ident(ident: &str) -> bool {
    // Go's `isLetter`/`isDigit` of the scanner.
    let letter = |c: char| c.is_ascii_alphabetic() || (!c.is_ascii() && c.is_alphabetic());
    let digit = |c: char| c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric());
    if ident.is_empty() {
        return false;
    }
    let (mut rest, mut consumed) = match ident.strip_prefix('_') {
        Some(r) => (r, true),
        None => (ident, false),
    };
    if rest.is_empty() {
        return true;
    }
    if let Some(r) = rest.strip_prefix('#') {
        rest = r;
        consumed = false;
    }
    if !consumed && rest.chars().next().is_some_and(digit) {
        return false;
    }
    rest.chars()
        .all(|c| letter(c) || digit(c) || c == '_' || c == '$')
}

fn in_ranges(table: &[(u32, u32)], c: u32) -> bool {
    let i = table.partition_point(|&(_, hi)| hi < c);
    table.get(i).is_some_and(|&(lo, _)| lo <= c)
}

/// Go's `strconv.IsPrint` (identical to `unicode.IsPrint`): letters, marks, numbers,
/// punctuation and symbols (categories L, M, N, P, S) plus the ASCII space.
pub fn is_print(c: char) -> bool {
    in_ranges(print_tables::IS_PRINT, u32::from(c))
}

/// Go's `strconv.IsGraphic`: printable or a Unicode space separator (`Zs`).
pub fn is_graphic(c: char) -> bool {
    is_print(c) || in_ranges(print_tables::IS_GRAPHIC_EXTRA, u32::from(c))
}

/// Go's `literal.String.Quote`: `s` as a single-line, double-quoted CUE string.
pub fn quote(s: &str) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
            out.push(c);
            continue;
        }
        if is_print(c) {
            out.push(c);
            continue;
        }
        out.push('\\');
        match c {
            '\x07' => out.push('a'),
            '\x08' => out.push('b'),
            '\x0c' => out.push('f'),
            '\n' => out.push('n'),
            '\r' => out.push('r'),
            '\t' => out.push('t'),
            '\x0b' => out.push('v'),
            c if (c as u32) < 0x10000 => {
                let _ = write!(out, "u{:04x}", c as u32);
            }
            c => {
                let _ = write!(out, "U{:08x}", c as u32);
            }
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
#[allow(clippy::needless_raw_string_hashes)]
mod tests {
    use super::*;

    fn s(lit: &str) -> String {
        match unquote(lit) {
            Ok(Unquoted::Str(s)) => s,
            other => format!("ERR {other:?}"),
        }
    }

    #[test]
    fn simple() {
        assert_eq!(s(r#""abc""#), "abc");
        assert_eq!(s(r#""a\nb\t\"\\\/""#), "a\nb\t\"\\/");
        assert_eq!(s(r#""日本\U00008a9e""#), "日本語");
        assert_eq!(s(r#""😀""#), "\u{1F600}");
        assert_eq!(s(r##"#"a\nb"#"##), "a\\nb");
        assert_eq!(s(r##"#"a\#nb"#"##), "a\nb");
        assert_eq!(s(r##"#""hello""#"##), "\"hello\"");
        assert_eq!(s(r#""""#), "");
        assert_eq!(
            unquote(r"'\xffÿ\101'"),
            Ok(Unquoted::Bytes(vec![0xff, 0xc3, 0xbf, b'A']))
        );
        assert_eq!(unquote(r#""\uD800""#), Err(LiteralError::Surrogate));
        assert_eq!(unquote("\"\\é\""), Err(LiteralError::Syntax));
    }

    #[test]
    fn multiline() {
        assert_eq!(
            s("\"\"\"\n    a\n      b\n\n    c\n    \"\"\""),
            "a\n  b\n\nc"
        );
        assert_eq!(s("\"\"\"\n  a \\\n  b\n  \"\"\""), "a b");
        assert_eq!(s("\"\"\"\r\n  a\r\n  \"\"\""), "a");
        assert_eq!(s("\"\"\"\n  \"\"\""), "");
        assert!(matches!(
            unquote("\"\"\"\n  a\n b\n  \"\"\""),
            Err(LiteralError::Whitespace { .. })
        ));
    }

    #[test]
    fn interpolation() {
        let src = r#""a\(x)b\(y)c""#;
        let segs = [Span::new(0, 4), Span::new(5, 9), Span::new(10, 13)];
        assert_eq!(segs[1].text(src), r")b\(");
        assert_eq!(
            unquote_interpolation(src, &segs),
            Ok(vec![
                Unquoted::Str("a".into()),
                Unquoted::Str("b".into()),
                Unquoted::Str("c".into())
            ])
        );
    }

    #[test]
    fn quote_uses_go_print_tables() {
        // U+0378 is unassigned (not L/M/N/P/S), U+00A0 and U+2028 are spaces, U+00AD is a
        // format character: Go escapes all of them. `é` and U+1F600 are printable.
        assert_eq!(
            quote("\u{378}\u{a0}\u{2028}\u{ad}é\u{1f600}\u{e0001}"),
            "\"\\u0378\\u00a0\\u2028\\u00adé\u{1f600}\\U000e0001\""
        );
        assert!(is_graphic('\u{a0}') && !is_print('\u{a0}'));
    }
}
