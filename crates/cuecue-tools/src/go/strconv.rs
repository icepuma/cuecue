//! The parts of Go's `strconv` the Go tooling here needs.

use std::fmt::Write as _;

/// `strconv.IsPrint`.
pub(crate) fn is_print(r: char) -> bool {
    super::unicode::is_print(r)
}

/// `strconv.QuoteRune`.
pub(crate) fn quote_rune(r: char) -> String {
    let mut out = String::from("'");
    append_escaped_rune(&mut out, r, '\'');
    out.push('\'');
    out
}

/// `strconv.Quote`.
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for r in s.chars() {
        append_escaped_rune(&mut out, r, '"');
    }
    out.push('"');
    out
}

/// Go's `appendEscapedRune` (neither ASCII-only nor graphic-only).
fn append_escaped_rune(out: &mut String, r: char, quote: char) {
    if r == quote || r == '\\' {
        out.push('\\');
        out.push(r);
        return;
    }
    if is_print(r) {
        out.push(r);
        return;
    }
    match r {
        '\x07' => out.push_str(r"\a"),
        '\x08' => out.push_str(r"\b"),
        '\x0c' => out.push_str(r"\f"),
        '\n' => out.push_str(r"\n"),
        '\r' => out.push_str(r"\r"),
        '\t' => out.push_str(r"\t"),
        '\x0b' => out.push_str(r"\v"),
        _ => {
            let u = u32::from(r);
            if u < 0x20 || u == 0x7f {
                let _ = write!(out, r"\x{u:02x}");
            } else if u < 0x10000 {
                let _ = write!(out, r"\u{u:04x}");
            } else {
                let _ = write!(out, r"\U{u:08x}");
            }
        }
    }
}

/// `strconv.Unquote`, as bytes (escapes may produce invalid UTF-8); `None` for invalid
/// syntax.
pub(crate) fn unquote(s: &[u8]) -> Option<Vec<u8>> {
    let (out, rem) = unquote_prefix(s)?;
    rem.is_empty().then_some(out)
}

/// Go's `unquote(in, true)`: the unquoted text and the rest after the literal.
fn unquote_prefix(inp: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    if inp.len() < 2 {
        return None;
    }
    let quote = inp[0];
    let end = inp[1..].iter().position(|&c| c == quote)? + 2;
    match quote {
        b'`' => {
            let out = inp[1..end - 1]
                .iter()
                .copied()
                .filter(|&c| c != b'\r')
                .collect();
            Some((out, &inp[end..]))
        }
        b'"' | b'\'' => {
            let lit = &inp[..end];
            if !lit.contains(&b'\\') && !lit.contains(&b'\n') {
                let body = &inp[1..end - 1];
                let valid = if quote == b'"' {
                    std::str::from_utf8(body).is_ok()
                } else {
                    let (r, n) = super::scanner::decode_rune(body);
                    2 + n == end && (r != 0xFFFD || n != 1)
                };
                if valid {
                    return Some((body.to_vec(), &inp[end..]));
                }
            }
            let mut buf = Vec::new();
            let mut rest = &inp[1..];
            while let Some(&c0) = rest.first()
                && c0 != quote
            {
                let (r, multibyte, tail) = unquote_char(rest, quote)?;
                if c0 == b'\n' {
                    return None;
                }
                rest = tail;
                match u8::try_from(r) {
                    Ok(b) if b < 0x80 || !multibyte => buf.push(b),
                    _ => {
                        let c = char::from_u32(r).unwrap_or('\u{FFFD}');
                        buf.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                    }
                }
                if quote == b'\'' {
                    break;
                }
            }
            if rest.first() != Some(&quote) {
                return None;
            }
            Some((buf, &rest[1..]))
        }
        _ => None,
    }
}

/// `strconv.UnquoteChar`: the value, whether it is a multibyte rune, and the tail.
fn unquote_char(s: &[u8], quote: u8) -> Option<(u32, bool, &[u8])> {
    let c = *s.first()?;
    if c == quote && (quote == b'\'' || quote == b'"') {
        return None;
    }
    if c >= 0x80 {
        let (r, size) = super::scanner::decode_rune(s);
        return Some((u32::try_from(r).unwrap_or(0xFFFD), true, &s[size..]));
    }
    if c != b'\\' {
        return Some((u32::from(c), false, &s[1..]));
    }
    let c = *s.get(1)?;
    let s = &s[2..];
    let value = match c {
        b'a' => 7,
        b'b' => 8,
        b'f' => 12,
        b'n' => 10,
        b'r' => 13,
        b't' => 9,
        b'v' => 11,
        b'x' | b'u' | b'U' => {
            let n = match c {
                b'x' => 2,
                b'u' => 4,
                _ => 8,
            };
            let digits = s.get(..n)?;
            let mut v: u32 = 0;
            for &d in digits {
                v = (v << 4) | char::from(d).to_digit(16)?;
            }
            if c == b'x' {
                return Some((v, false, &s[n..]));
            }
            char::from_u32(v)?;
            return Some((v, true, &s[n..]));
        }
        b'0'..=b'7' => {
            let mut v = u32::from(c - b'0');
            for &d in s.get(..2)? {
                if !(b'0'..=b'7').contains(&d) {
                    return None;
                }
                v = (v << 3) | u32::from(d - b'0');
            }
            if v > 255 {
                return None;
            }
            return Some((v, false, &s[2..]));
        }
        b'\\' => u32::from(b'\\'),
        b'\'' | b'"' => {
            if c != quote {
                return None;
            }
            u32::from(c)
        }
        _ => return None,
    };
    Some((value, false, s))
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_like_go() {
        assert_eq!(super::quote_rune('\u{201c}'), "'“'");
        assert_eq!(super::quote_rune('\0'), r"'\x00'");
        assert_eq!(super::quote("a\"\u{7f}"), r#""a\"\x7f""#);
        let u = |s: &str| {
            super::unquote(s.as_bytes()).map(|b| String::from_utf8_lossy(&b).into_owned())
        };
        assert_eq!(u(r#""go/constant""#).as_deref(), Some("go/constant"));
        assert_eq!(u("`a\\b`").as_deref(), Some("a\\b"));
        assert_eq!(u(r#""é\x41""#).as_deref(), Some("éA"));
        assert_eq!(u("'x'").as_deref(), Some("x"));
        assert_eq!(u("'xy'"), None);
        assert_eq!(u(r#""a"b""#), None);
    }
}
