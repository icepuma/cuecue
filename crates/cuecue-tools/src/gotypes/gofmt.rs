//! `go/format.Source` for the Go source the generator writes: declarations of named types
//! built from struct, slice, map, pointer and named types, with `//` doc comments and
//! `/* ... */` notes after types. It indents by brace depth, normalizes spaces and blank
//! lines, places notes as `go/printer` does in field lists, and reformats top-level doc
//! comments (`go/doc/comment`).

/// One scanned line: its text without indentation and where it nests.
struct Line {
    text: String,
    /// Depth of the line's own indentation.
    depth: usize,
    /// For a field line: the number of fields of its struct.
    struct_fields: Option<usize>,
}

/// Whether `b` at `i` starts a comment, string or rune, returning its end.
fn skip_literal(b: &[u8], i: usize) -> Option<usize> {
    let close = |from: usize, q: u8, esc: bool| {
        let mut j = from;
        while j < b.len() {
            if esc && b[j] == b'\\' {
                j += 2;
                continue;
            }
            if b[j] == q {
                return j + 1;
            }
            j += 1;
        }
        b.len()
    };
    match b[i] {
        b'"' => Some(close(i + 1, b'"', true)),
        b'\'' => Some(close(i + 1, b'\'', true)),
        b'`' => Some(close(i + 1, b'`', false)),
        b'/' if b.get(i + 1) == Some(&b'*') => Some(
            b[i + 2..]
                .windows(2)
                .position(|w| w == b"*/")
                .map_or(b.len(), |p| i + 2 + p + 2),
        ),
        b'/' if b.get(i + 1) == Some(&b'/') => Some(b.len()),
        _ => None,
    }
}

/// The text with runs of spaces outside literals and comments collapsed to one, and the
/// net brace depth change.
fn normalize(s: &str) -> (String, isize, bool) {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut delta = 0isize;
    let mut opens = false;
    let mut i = 0;
    while i < b.len() {
        if let Some(end) = skip_literal(b, i) {
            out.push_str(&s[i..end]);
            i = end;
            continue;
        }
        match b[i] {
            b' ' | b'\t' => {
                while i < b.len() && matches!(b[i], b' ' | b'\t') {
                    i += 1;
                }
                if i < b.len() {
                    out.push(' ');
                }
                continue;
            }
            b'{' | b'(' => {
                delta += 1;
                opens = true;
            }
            b'}' | b')' => delta -= 1,
            _ => {}
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, delta, opens)
}

/// Removes the blank before a `/* ... */` note that is followed by more on its line, as
/// `go/printer` places it after a vtab in a field list of several fields.
fn glue_note(s: &str) -> String {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') && i > 0 && b[i - 1] == b' ' {
            let end = skip_literal(b, i).unwrap_or(b.len());
            if end < b.len() {
                return format!("{}{}", &s[..i - 1], &s[i..]);
            }
            return s.to_owned();
        }
        match skip_literal(b, i) {
            Some(end) => i = end,
            None => i += 1,
        }
    }
    s.to_owned()
}

/// Formats `src` as `go/format.Source` does for the generator's output.
pub(crate) fn source(src: &str) -> String {
    // Scan lines, tracking depth and the fields of each struct.
    let mut lines: Vec<Option<Line>> = Vec::new();
    let mut depth = 0usize;
    // Open blocks: whether a struct, its field lines.
    let mut stack: Vec<(bool, Vec<usize>)> = Vec::new();
    for raw in src.split('\n') {
        let t = raw.trim();
        if t.is_empty() {
            lines.push(None);
            continue;
        }
        let (text, delta, opens) = normalize(t);
        let closes_first = t.starts_with('}') || t.starts_with(')');
        let own = if closes_first {
            depth.saturating_sub(1)
        } else {
            depth
        };
        let idx = lines.len();
        if !closes_first
            && !t.starts_with("//")
            && let Some((true, fields)) = stack.last_mut()
        {
            fields.push(idx);
        }
        lines.push(Some(Line {
            text,
            depth: own,
            struct_fields: None,
        }));
        let mut d = delta;
        if closes_first {
            if let Some((_, fields)) = stack.pop() {
                for &f in &fields {
                    if let Some(l) = lines[f].as_mut() {
                        l.struct_fields = Some(fields.len());
                    }
                }
            }
            depth = depth.saturating_sub(1);
            d += 1;
        }
        if d > 0 && opens {
            let is_struct = t.ends_with("struct {");
            stack.push((is_struct, Vec::new()));
            depth += 1;
        } else if d < 0 {
            for _ in 0..d.unsigned_abs() {
                if let Some((_, fields)) = stack.pop() {
                    for &f in &fields {
                        if let Some(l) = lines[f].as_mut() {
                            l.struct_fields = Some(fields.len());
                        }
                    }
                }
                depth = depth.saturating_sub(1);
            }
        }
    }

    let mut out: Vec<String> = Vec::new();
    let mut pending_blank = false;
    // The kind of the last top-level line: the import block's close or other.
    let mut after_import = false;
    let mut i = 0;
    while i < lines.len() {
        let Some(l) = &lines[i] else {
            pending_blank = !out.is_empty();
            i += 1;
            continue;
        };
        // A top-level doc comment block: reformatted when it abuts a declaration.
        if l.depth == 0 && l.text.starts_with("//") {
            let mut j = i;
            let mut block = Vec::new();
            while let Some(Some(c)) = lines.get(j) {
                if !c.text.starts_with("//") {
                    break;
                }
                block.push(c.text.clone());
                j += 1;
            }
            let abuts = matches!(lines.get(j), Some(Some(_)));
            let block = if abuts {
                crate::gotypes::doccomment::format(&block)
            } else {
                block
            };
            if after_import {
                pending_blank = true;
            }
            if pending_blank {
                out.push(String::new());
            }
            pending_blank = false;
            after_import = false;
            out.extend(block);
            i = j;
            continue;
        }
        let closes = l.text.starts_with('}') || l.text.starts_with(')');
        let prev_opens = out
            .last()
            .is_some_and(|p| p.ends_with('{') || p.ends_with('('));
        if l.depth == 0 && after_import && !closes {
            pending_blank = true;
        }
        // A blank line before a closing brace stays only after a comment.
        let prev_comment = out.last().is_some_and(|p| p.trim_start().starts_with("//"));
        if pending_blank && (!closes || prev_comment) && !prev_opens {
            out.push(String::new());
        }
        pending_blank = false;
        let mut text = l.text.clone();
        if l.struct_fields.is_some_and(|n| n >= 2) {
            text = glue_note(&text);
        }
        if l.depth == 0 {
            after_import = text == ")";
        }
        out.push(format!("{}{text}", "\t".repeat(l.depth)));
        i += 1;
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}
