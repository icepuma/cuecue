//! The parts of Go's `strconv` the Go tooling here needs.

pub(crate) use cuecue_stdlib::text::strconv::quote;
pub(crate) use cuecue_syntax::go::unquote;

/// `strconv.IsPrint`.
pub(crate) fn is_print(r: char) -> bool {
    super::unicode::is_print(r)
}

/// `strconv.QuoteRune`.
pub(crate) fn quote_rune(r: char) -> String {
    cuecue_stdlib::text::strconv::quote_rune(i64::from(u32::from(r)))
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
