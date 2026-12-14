//! Go string and rune literals used by CUE package loading, Go source and templates.

/// Decodes one UTF-8 rune like Go's `utf8.DecodeRune`: invalid input yields (U+FFFD, 1).
pub fn decode_rune(s: &[u8]) -> (u32, usize) {
    let n = match s.first() {
        None => return (0xFFFD, 0),
        Some(b) if *b < 0x80 => return (u32::from(*b), 1),
        Some(b) if *b >= 0xF0 => 4,
        Some(b) if *b >= 0xE0 => 3,
        Some(_) => 2,
    };
    match s.get(..n).and_then(|p| std::str::from_utf8(p).ok()) {
        Some(p) => (p.chars().next().map_or(0xFFFD, u32::from), n),
        None => (0xFFFD, 1),
    }
}

/// `strconv.Unquote`, as bytes (escapes may produce invalid UTF-8); `None` for invalid
/// syntax.
pub fn unquote(inp: &[u8]) -> Option<Vec<u8>> {
    let (&quote, tail) = inp.split_first()?;
    let (&end, body) = tail.split_last()?;
    if quote != end {
        return None;
    }
    match quote {
        b'`' if !body.contains(&quote) => {
            Some(body.iter().copied().filter(|&c| c != b'\r').collect())
        }
        b'"' | b'\'' => {
            if !body.contains(&b'\\')
                && !body.contains(&b'\n')
                && !body.contains(&quote)
                && let Ok(text) = std::str::from_utf8(body)
                && (quote == b'"' || text.chars().nth(1).is_none())
            {
                return Some(body.to_vec());
            }
            let mut buf = Vec::with_capacity(inp.len() - 2);
            let mut rest = tail;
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
            (rest == [quote]).then_some(buf)
        }
        _ => None,
    }
}

/// `strconv.UnquoteChar`: the value, whether it is a multibyte rune, and the tail.
pub fn unquote_char(s: &[u8], quote: u8) -> Option<(u32, bool, &[u8])> {
    let c = *s.first()?;
    if c == quote && (quote == b'\'' || quote == b'"') {
        return None;
    }
    if c >= 0x80 {
        let (r, size) = decode_rune(s);
        return Some((r, true, &s[size..]));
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
    use super::{decode_rune, unquote, unquote_char};
    use crate::scope::go_unquote;

    #[test]
    fn import_paths_use_go_quoting() {
        assert_eq!(go_unquote(r#""foo\u002fbar""#).as_deref(), Some("foo/bar"));
        assert_eq!(go_unquote("'λ'").as_deref(), Some("λ"));
        assert_eq!(go_unquote(r"'\U0001F600'").as_deref(), Some("😀"));
        assert_eq!(go_unquote("`foo\r\nbar`").as_deref(), Some("foo\nbar"));
        for lit in [
            "#\"foo\"#",
            "\"\"\"\nfoo\n\"\"\"",
            "'foo'",
            r#""foo\/bar""#,
            r#""\uD800""#,
            r#""\U00110000""#,
            r#""\400""#,
            r#""\x0""#,
            "\"a\nb\"",
            "\"a\"b",
            "`a`b",
        ] {
            assert_eq!(go_unquote(lit), None, "{lit}");
        }
    }

    #[test]
    fn byte_escapes_and_unicode_escapes_differ() {
        let lit = r#""\xff\377\u00ff\"""#;
        assert_eq!(
            unquote(lit.as_bytes()),
            Some(vec![255, 255, 195, 191, b'"'])
        );
        assert_eq!(go_unquote(lit), None);
        assert_eq!(unquote_char(br"\xFF!", b'"'), Some((255, false, &b"!"[..])));
        assert_eq!(
            unquote_char(br"\u00FF!", b'"'),
            Some((255, true, &b"!"[..]))
        );
    }

    #[test]
    fn malformed_utf8_consumes_one_byte() {
        assert_eq!(decode_rune(b""), (0xfffd, 0));
        assert_eq!(decode_rune(b"\xe2\x82"), (0xfffd, 1));
        assert_eq!(decode_rune("�".as_bytes()), (0xfffd, 3));
        assert_eq!(unquote(b"`\xff`"), Some(vec![255]));
        assert_eq!(unquote(b"\"\xff\"").as_deref(), Some("�".as_bytes()));
    }
}
