//! Identifier and string-literal helpers: Go's `ast.IsValidIdent`, `literal.String.Quote` and
//! `strconv.Quote`.

use std::fmt::Write as _;

fn is_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || (!c.is_ascii() && c.is_alphabetic())
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric())
}

/// Go's `ast.IsValidIdent`.
pub(crate) fn is_valid_ident(ident: &str) -> bool {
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
    if !consumed && rest.chars().next().is_some_and(is_digit) {
        return false;
    }
    rest.chars()
        .all(|c| is_letter(c) || is_digit(c) || c == '_' || c == '$')
}

/// Go's `ast.StringLabelNeedsQuoting`.
pub(crate) fn label_needs_quoting(name: &str) -> bool {
    name.starts_with('#') || name.starts_with('_') || !is_valid_ident(name)
}

/// Go's `strconv.IsPrint`, approximated: Unicode letters, marks, numbers, punctuation and
/// symbols plus ASCII space. Other spaces, controls and format characters are not printable.
pub(crate) fn is_print(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    !matches!(c as u32,
        0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2 | 0x180e
        | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f
        | 0xd800..=0xdfff | 0xe000..=0xf8ff | 0xfeff | 0xfff9..=0xfffb
        | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a
        | 0xe0001 | 0xe0020..=0xe007f | 0xf0000..=0x0010_ffff)
}

/// How [`quote_with`] writes a string (Go's `literal.Form`).
#[derive(Clone, Copy, Default)]
pub(crate) struct Form {
    /// `WithOptionalTabIndent(n)`: a string with a newline becomes multi-line, indented `n` tabs.
    pub(crate) optional_tabs: Option<usize>,
    /// `WithOptionalHashes`: use `#"…"#` instead of escapes for `"` and `\`.
    pub(crate) hashes: bool,
}

/// Go's `literal.String.Quote`.
pub(crate) fn quote(s: &str) -> String {
    quote_with(s, Form::default())
}

/// Go's `literal.String` with the options of `form`.
pub(crate) fn quote_with(s: &str, form: Form) -> String {
    let multiline = form.optional_tabs.is_some() && s.contains('\n');
    let indent = "\t".repeat(form.optional_tabs.unwrap_or(0));
    let hash_count = if multiline {
        required_hash_count(s)
    } else if form.hashes {
        single_line_hash_count(s)
    } else {
        0
    };
    let hashes = "#".repeat(hash_count);
    let mut out = String::with_capacity(s.len() + 2);
    out.push_str(&hashes);
    if multiline {
        out.push_str("\"\"\"\n");
        if s.is_empty() {
            out.push_str(&indent);
            out.push_str("\"\"\"");
            return out;
        }
        if !s.starts_with('\n') {
            out.push_str(&indent);
        }
    } else {
        out.push('"');
    }
    if !multiline && hash_count > 0 {
        out.push_str(s);
    } else {
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if multiline && c == '\n' {
                out.push('\n');
                if chars.peek().is_some_and(|&n| n != '\n') {
                    out.push_str(&indent);
                }
                continue;
            }
            escape_rune(&mut out, c, multiline, &hashes);
        }
    }
    if multiline {
        out.push('\n');
        out.push_str(&indent);
        out.push_str("\"\"\"");
    } else {
        out.push('"');
    }
    out.push_str(&hashes);
    out
}

fn escape_rune(out: &mut String, c: char, multiline: bool, hashes: &str) {
    if (!multiline && c == '"') || c == '\\' {
        out.push('\\');
        out.push_str(hashes);
        out.push(c);
        return;
    }
    if is_print(c) {
        out.push(c);
        return;
    }
    out.push('\\');
    out.push_str(hashes);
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

fn required_hash_count(s: &str) -> usize {
    let b = s.as_bytes();
    let mut hash_count = 0;
    let mut i = 0;
    while let Some(j) = s[i..].find("\"\"\"") {
        i += j + 3;
        while i < b.len() && b[i] == b'"' {
            i += 1;
        }
        let e = i - 1;
        while i < b.len() && b[i] == b'#' {
            i += 1;
        }
        hash_count = hash_count.max(i - e);
    }
    hash_count
}

fn single_line_hash_count(s: &str) -> usize {
    if !s.contains(['\\', '"']) || s.starts_with("\"\"") {
        return 0;
    }
    let mut hash_count = 1;
    for (i, c) in s.char_indices() {
        if !is_print(c) {
            return 0;
        }
        if c == '"' || c == '\\' {
            let run = s[i + 1..].bytes().take_while(|&b| b == b'#').count();
            hash_count = hash_count.max(run + 1);
        }
    }
    hash_count
}

/// Go's `strconv.Quote` (`%q`).
pub(crate) fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if is_print(c) => out.push(c),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0b' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c if (c as u32) < 0x10000 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => {
                let _ = write!(out, "\\U{:08x}", c as u32);
            }
        }
    }
    out.push('"');
    out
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
}
