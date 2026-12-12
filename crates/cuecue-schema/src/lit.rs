//! Identifier and string-literal helpers: Go's `ast.IsValidIdent`, `literal.String.Quote` and
//! `strconv.Quote`.

pub(crate) use cuecue_syntax::literal::{
    Form, go_quote, is_valid_ident, label_needs_quoting, quote, quote_with,
};

pub(crate) fn quote_bytes(b: &[u8], tabs: usize) -> String {
    cuecue_syntax::literal::quote_bytes(b, Some(&"\t".repeat(tabs)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote("a\"b"), r#""a\"b""#);
        assert_eq!(quote("\u{a0}"), r#""\u00a0""#);
        let hashed = Form {
            optional_tabs: Some(1),
            hashes: true,
        };
        assert_eq!(quote_with(r"^\d$", hashed), r##"#"^\d$"#"##);
        assert_eq!(quote_with("a\nb", hashed), "\"\"\"\n\ta\n\tb\n\t\"\"\"");
        assert!(is_valid_ident("#foo") && is_valid_ident("$ref") && !is_valid_ident("a-b"));
        assert!(label_needs_quoting("_x") && !label_needs_quoting("$ref"));
    }

    #[test]
    fn bytes() {
        assert_eq!(super::quote_bytes(b"a'\xff", 0), r"'a\'\xff'");
        assert_eq!(
            super::quote_bytes(b"\x01\nb", 1),
            "'''\n\t\\x01\n\tb\n\t'''"
        );
    }
}
