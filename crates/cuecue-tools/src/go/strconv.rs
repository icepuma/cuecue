//! The parts of Go's `strconv` the Go tooling here needs.

pub(crate) use cuecue_syntax::go::unquote;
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
