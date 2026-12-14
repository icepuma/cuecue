//! CUE's `html` package (Go's `html.EscapeString` / `html.UnescapeString`).

#[path = "html_entities.rs"]
mod entities;

use std::borrow::Cow;

/// `html.Escape`: escapes `<`, `>`, `&`, `'` and `"`.
pub fn escape(s: &str) -> Cow<'_, str> {
    let Some(first) = s.find(['&', '\'', '<', '>', '"']) else {
        return Cow::Borrowed(s);
    };
    let mut out = String::with_capacity(s.len() + 8);
    out.push_str(&s[..first]);
    for c in s[first..].chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// `html.Unescape`: decodes named and numeric character references like a browser does.
pub fn unescape(s: &str) -> Cow<'_, str> {
    let Some(first) = s.find('&') else {
        return Cow::Borrowed(s);
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(&s[..first]);
    let mut rest = &s[first..];
    while !rest.is_empty() {
        let used = unescape_entity(rest, &mut out);
        rest = &rest[used..];
        let next = rest.find('&').unwrap_or(rest.len());
        out.push_str(&rest[..next]);
        rest = &rest[next..];
    }
    Cow::Owned(out)
}

/// Go's `replacementTable`: what `&#x80;`..`&#x9F;` decode to (Windows-1252).
const C1_REPLACEMENT: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

fn lookup(name: &[u8]) -> Option<(u32, u32)> {
    entities::ENTITIES
        .binary_search_by(|e| e.0.as_bytes().cmp(name))
        .ok()
        .map(|i| (entities::ENTITIES[i].1, entities::ENTITIES[i].2))
}

fn push_u32(out: &mut String, c: u32) {
    out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
}

/// Decodes the reference at the start of `s` (which starts with `&`) into `out`; returns the
/// number of bytes consumed. A port of Go's `unescapeEntity` (non-attribute mode).
fn unescape_entity(src: &str, out: &mut String) -> usize {
    let bytes = src.as_bytes();
    if bytes.len() <= 1 {
        out.push('&');
        return 1;
    }
    let mut i = 1;
    if bytes[i] == b'#' {
        if bytes.len() <= 3 {
            out.push('&');
            return 1;
        }
        i += 1;
        let hex = matches!(bytes[i], b'x' | b'X');
        if hex {
            i += 1;
        }
        // Go accumulates into an int32 rune and lets it wrap.
        let mut val: i32 = 0;
        while i < bytes.len() {
            let c = bytes[i];
            i += 1;
            let digit = match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' if hex => Some(c - b'a' + 10),
                b'A'..=b'F' if hex => Some(c - b'A' + 10),
                _ => None,
            };
            if let Some(digit) = digit {
                val = val
                    .wrapping_mul(if hex { 16 } else { 10 })
                    .wrapping_add(i32::from(digit));
                continue;
            }
            if c != b';' {
                i -= 1;
            }
            break;
        }
        if i <= 3 {
            out.push('&');
            return 1;
        }
        let c = match u32::try_from(val) {
            Ok(x @ 0x80..=0x9F) => C1_REPLACEMENT[(x - 0x80) as usize],
            Ok(x) if x != 0 => char::from_u32(x).unwrap_or('\u{FFFD}'),
            _ => '\u{FFFD}',
        };
        out.push(c);
        return i;
    }
    while i < bytes.len() {
        let c = bytes[i];
        i += 1;
        if c.is_ascii_alphanumeric() {
            continue;
        }
        if c != b';' {
            i -= 1;
        }
        break;
    }
    let name = &bytes[1..i];
    if !name.is_empty() {
        if let Some((first, second)) = lookup(name) {
            push_u32(out, first);
            if second != 0 {
                push_u32(out, second);
            }
            return i;
        }
        let max = (name.len() - 1).min(entities::LONGEST_WITHOUT_SEMICOLON);
        for j in (2..=max).rev() {
            if let Some((first, 0)) = lookup(&name[..j]) {
                push_u32(out, first);
                return j + 1;
            }
        }
    }
    out.push_str(&src[..i]);
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        assert_eq!(
            escape(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&#34;x&#34;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
        assert_eq!(
            unescape("&lt;&amp;&#225;&#xE1;&aacute;&notit;&#x80;&#0;&;&"),
            "<&ááá¬it;€\u{FFFD}&;&"
        );
    }
}
