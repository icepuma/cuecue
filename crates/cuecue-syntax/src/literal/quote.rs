//! CUE literal forms and Go diagnostic quoting.
use super::is_print;
use std::fmt::Write as _;
/// How [`quote_with`] writes a string (Go's `literal.Form`).
#[derive(Clone, Copy, Default, Debug)]
pub struct Form {
    /// `WithOptionalTabIndent(n)`: a string with a newline becomes multi-line, indented `n` tabs.
    pub optional_tabs: Option<usize>,
    /// `WithOptionalHashes`: use `#"…"#` instead of escapes for `"` and `\`.
    pub hashes: bool,
}

/// Go's `literal.String.Quote`.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    append_quote(&mut out, s);
    out
}

/// Append a single-line string literal.
pub fn append_quote(out: &mut String, s: &str) {
    out.push('"');
    append_escaped(out, s);
    out.push('"');
}

/// Append the contents of a single-line string literal.
pub fn append_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        escape_rune(out, c, false, "");
    }
}

/// Go's literal.String with the given options.
pub fn quote_with(s: &str, form: Form) -> String {
    quote_indented(s, form, "\t")
}

/// Quote using the formatter's indentation unit.
pub fn quote_indented(s: &str, form: Form, unit: &str) -> String {
    let multiline = form.optional_tabs.is_some() && s.contains('\n');
    let indent = if multiline {
        unit.repeat(form.optional_tabs.unwrap_or(0))
    } else {
        String::new()
    };
    let hash_count = if multiline {
        required_hash_count(s, b'"')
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

fn required_hash_count(s: &str, quote: u8) -> usize {
    let b = s.as_bytes();
    let triple = [quote; 3];
    let mut hash_count = 0;
    let mut i = 0;
    while let Some(j) = b[i..].windows(3).position(|w| w == triple) {
        i += j + 3;
        while i < b.len() && b[i] == quote {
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
pub fn go_quote(s: &str) -> String {
    go_quoted(s, '"')
}

/// Go's `strconv.QuoteRune`.
pub(crate) fn go_quote_rune(c: char) -> String {
    go_quoted(c.encode_utf8(&mut [0; 4]), '\'')
}

fn go_quoted(s: &str, delimiter: char) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push(delimiter);
    for c in s.chars() {
        match c {
            c if c == delimiter || c == '\\' => {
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
    out.push(delimiter);
    out
}

/// Go's `literal.Bytes.WithOptionalIndent.Quote`: bytes that are not UTF-8 and
/// control characters as `\xNN`, multi-line `'''` if there is a newline.
pub fn quote_bytes(b: &[u8], indent: Option<&str>) -> String {
    let multiline = indent.is_some() && b.contains(&b'\n');
    let indent = indent.unwrap_or_default();
    let lossy = String::from_utf8_lossy(b);
    let hashes = "#".repeat(if multiline {
        required_hash_count(&lossy, b'\'')
    } else {
        0
    });
    let mut out = String::with_capacity(b.len() + 2);
    out.push_str(&hashes);
    if multiline {
        out.push_str("\'\'\'\n");
        if b.first() != Some(&b'\n') {
            out.push_str(indent);
        }
    } else {
        out.push('\'');
    }
    let mut rest = b;
    while !rest.is_empty() {
        let Some((c, width)) = utf8_first(rest) else {
            let _ = write!(out, "\\{hashes}x{:02x}", rest[0]);
            rest = &rest[1..];
            continue;
        };
        rest = &rest[width..];
        if multiline && c == '\n' {
            out.push('\n');
            if rest.first().is_some_and(|&n| n != b'\n') {
                out.push_str(indent);
            }
            continue;
        }
        if (!multiline && c == '\'') || c == '\\' {
            out.push('\\');
            out.push_str(&hashes);
            out.push(c);
        } else if is_print(c) {
            out.push(c);
        } else if (c as u32) < 0x20 || c == '\x7f' {
            match c {
                '\x07' | '\x08' | '\x0c' | '\n' | '\r' | '\t' | '\x0b' => {
                    escape_rune(&mut out, c, multiline, &hashes);
                }
                _ => {
                    let _ = write!(out, "\\{hashes}x{:02x}", c as u32);
                }
            }
        } else {
            escape_rune(&mut out, c, multiline, &hashes);
        }
    }
    if multiline {
        out.push('\n');
        out.push_str(indent);
        out.push_str("\'\'\'");
    } else {
        out.push('\'');
    }
    out.push_str(&hashes);
    out
}

/// The first UTF-8 character of `b` and its width, if `b` starts with a valid one.
fn utf8_first(b: &[u8]) -> Option<(char, usize)> {
    let w = match b[0] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return None,
    };
    let c = std::str::from_utf8(b.get(..w)?).ok()?.chars().next()?;
    Some((c, w))
}
