//! txtpbfmt's `wrap` package (string wrapping meta comments) and the `go-wordwrap` package
//! it uses.

use super::ast::{Node, Value};
use super::parse::{Config, unquote_raw};

const INDENT: usize = 2;

/// `wrap.Strings`.
pub(crate) fn strings(nodes: &mut [Node], depth: usize, c: &Config) -> Result<(), String> {
    if c.wrap_strings_at_column == 0 && !c.wrap_strings_after_newlines {
        return Ok(());
    }
    for nd in nodes {
        if nd.children_same_line {
            continue;
        }
        wrap_node_strings(nd, depth, c)?;
        if let Some(cs) = &mut nd.children {
            strings(cs, depth + 1, c)?;
        }
    }
    Ok(())
}

fn wrap_node_strings(nd: &mut Node, depth: usize, c: &Config) -> Result<(), String> {
    let col = c.wrap_strings_at_column;
    if col > 0 && needs_wrapping_at_column(nd, depth, c) {
        wrap_lines_at_column(nd, depth, c)?;
    } else if col > 0
        && !c.wrap_strings_without_wordwrap
        && nd.values.len() == 1
        && !should_not_wrap_string(nd, c)
        && should_wrap_string(&nd.values[0], 0, c)
    {
        let len = depth * INDENT + nd.name.len() + 2 + nd.values[0].value.len();
        if len > col {
            nd.put_single_value_on_next_line = true;
        }
    }
    if c.wrap_strings_after_newlines && needs_wrapping_after_newlines(nd) {
        wrap_lines_after_newlines(nd)?;
    }
    Ok(())
}

fn is_triple(v: &str) -> bool {
    v.len() >= 3 && (v.starts_with("'''") || v.starts_with("\"\"\""))
}

fn should_wrap_string(v: &Value, max: isize, c: &Config) -> bool {
    if is_triple(&v.value) {
        return false;
    }
    if !v.value.is_empty() && !v.value.starts_with(['\'', '"']) {
        return false;
    }
    isize::try_from(v.value.len()).unwrap_or(isize::MAX) > max || c.wrap_strings_without_wordwrap
}

/// Go's `regexp.MustCompile("<.*>").Match`: a `<` with a `>` after it on the same line.
fn has_tag(s: &str) -> bool {
    s.split('\n')
        .any(|l| l.find('<').is_some_and(|i| l[i + 1..].contains('>')))
}

fn should_not_wrap_string(nd: &Node, c: &Config) -> bool {
    !c.wrap_html_strings && nd.values.iter().any(|v| has_tag(&v.value))
}

fn max_length(col: usize, buffer: usize, depth: usize) -> isize {
    let col = isize::try_from(col).unwrap_or(isize::MAX);
    let used = isize::try_from(buffer + depth * INDENT).unwrap_or(isize::MAX);
    col - used
}

fn needs_wrapping_at_column(nd: &Node, depth: usize, c: &Config) -> bool {
    let max = max_length(c.wrap_strings_at_column, 2, depth);
    !should_not_wrap_string(nd, c) && nd.values.iter().any(|v| should_wrap_string(v, max, c))
}

/// One token of `wrapLinesWithoutWordwrap`'s escape-aware regexp at the start of `s`, or
/// `None` for a newline (which `.` does not match).
fn escape_token(s: &[u8]) -> Option<usize> {
    let hex = |b: &u8| b.is_ascii_hexdigit();
    let run = |s: &[u8], f: &dyn Fn(&u8) -> bool, max: usize| {
        s.iter().take(max).take_while(|b| f(b)).count()
    };
    if s[0] == b'\\' && s.len() > 1 {
        let r = &s[2..];
        match s[1] {
            b'a' | b'b' | b'f' | b'n' | b'r' | b't' | b'v' | b'?' | b'\\' | b'\'' | b'"' => {
                return Some(2);
            }
            b'0'..=b'7' => {
                return Some(1 + run(&s[1..], &|b| (b'0'..=b'7').contains(b), 3));
            }
            b'x' if r.first().is_some_and(hex) => return Some(2 + run(r, &hex, 2)),
            b'u' if r.len() >= 4 && r[..4].iter().all(hex) => return Some(6),
            b'U' if r.len() >= 8 && r.starts_with(b"000") && r[3..8].iter().all(hex) => {
                return Some(10);
            }
            b'U' if r.len() >= 8 && r.starts_with(b"0010") && r[4..8].iter().all(hex) => {
                return Some(10);
            }
            _ => {}
        }
    }
    if s[0] == b'\n' {
        return None;
    }
    // `.`: one UTF-8 character, or one byte that is not valid UTF-8.
    let n = match s[0] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    };
    Some(
        if n > 1 && std::str::from_utf8(s.get(..n).unwrap_or(&[])).is_ok() {
            n
        } else {
            1
        },
    )
}

fn wrap_lines_without_wordwrap(s: &[u8], max: isize) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut line: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let Some(n) = escape_token(&s[i..]) else {
            i += 1;
            continue;
        };
        if isize::try_from(line.len() + n).unwrap_or(isize::MAX) > max {
            lines.push(std::mem::take(&mut line));
        }
        line.extend_from_slice(&s[i..i + n]);
        i += n;
    }
    lines.push(line);
    lines
}

fn adjust_line_length(nd: &mut Node, i: usize, line: &[u8], max: isize, num: usize) {
    let mut len = line.len();
    let (has_inline, has_pre) = match nd.values.get(i) {
        Some(v) => (!v.inline_comment.is_empty(), !v.pre_comments.is_empty()),
        None => (false, false),
    };
    if let Some(v) = nd.values.get(i)
        && has_inline
    {
        len += INDENT + v.inline_comment.len();
    }
    if i == 0 && num == 1 {
        len += nd.name.len();
    }
    if isize::try_from(len).unwrap_or(isize::MAX) > max {
        if has_inline {
            let v = &mut nd.values[i];
            let c = std::mem::take(&mut v.inline_comment);
            v.pre_comments.push(c);
        } else if i == 0 && !has_pre {
            nd.put_single_value_on_next_line = true;
        }
    }
}

fn wrap_lines_at_column(nd: &mut Node, depth: usize, c: &Config) -> Result<(), String> {
    let max = max_length(c.wrap_strings_at_column, 4, depth);
    let (s, quote) = unquote_raw(nd).map_err(|e| {
        format!(
            "skipping string wrapping on node {} (error unquoting string): {e}",
            super::parse::quote_go(nd.name.as_bytes())
        )
    })?;
    let lines: Vec<Vec<u8>> = if c.wrap_strings_without_wordwrap {
        wrap_lines_without_wordwrap(&s, max)
    } else {
        let lim = usize::try_from(max).map_or(u64::MAX, |m| (m as u64).wrapping_sub(1));
        word_wrap(&String::from_utf8_lossy(&s), lim)
            .split('\n')
            .map(|l| l.as_bytes().to_vec())
            .collect()
    };
    rebuild(nd, &lines, quote, |nd, i, line| {
        let mut line = line.to_vec();
        if !c.wrap_strings_without_wordwrap && i < lines.len() - 1 {
            line.push(b' ');
        }
        if c.wrap_strings_without_wordwrap {
            adjust_line_length(nd, i, &line, max, lines.len());
        }
        line
    });
    Ok(())
}

/// The values for `lines`, reusing the existing values (and their comments).
fn rebuild(
    nd: &mut Node,
    lines: &[Vec<u8>],
    quote: char,
    mut f: impl FnMut(&mut Node, usize, &[u8]) -> Vec<u8>,
) {
    let mut new = Vec::with_capacity(lines.len());
    let mut last = 0;
    for (i, line) in lines.iter().enumerate() {
        last = i;
        if i >= nd.values.len() {
            nd.values.push(Value::default());
        }
        let line = f(nd, i, line);
        let v = &mut nd.values[i];
        let mut s = String::new();
        s.push(quote);
        s.push_str(&String::from_utf8_lossy(&line));
        s.push(quote);
        v.value = s;
        new.push(i);
    }
    // `postWrapCollectComments`: comments of values beyond the new ones are kept.
    for i in last + 1..nd.values.len() {
        let v = nd.values[i].clone();
        nd.post_values_comments.extend(v.pre_comments);
        if !v.inline_comment.is_empty() {
            nd.post_values_comments.push(v.inline_comment);
        }
    }
    nd.values.truncate(new.len());
}

fn needs_wrapping_after_newlines(nd: &Node) -> bool {
    for v in &nd.values {
        let s = &v.value;
        if is_triple(s) {
            return false;
        }
        if !s.is_empty() && !s.starts_with(['\'', '"']) {
            return false;
        }
        let escapes = s.matches("\\x").count();
        #[allow(clippy::cast_precision_loss)]
        if escapes as f64 > s.len() as f64 * 0.1 {
            return false;
        }
        if let Some(i) = s.find("\\n")
            && i + 3 < s.len()
        {
            return true;
        }
    }
    false
}

fn wrap_lines_after_newlines(nd: &mut Node) -> Result<(), String> {
    let (s, quote) = unquote_raw(nd).map_err(|e| {
        format!(
            "skipping string wrapping on node {} (error unquoting string): {e}",
            super::parse::quote_go(nd.name.as_bytes())
        )
    })?;
    let s = String::from_utf8_lossy(&s).replace("\\n", "\\n\n");
    let s = s.strip_suffix('\n').unwrap_or(&s);
    let lines: Vec<Vec<u8>> = s.split('\n').map(|l| l.as_bytes().to_vec()).collect();
    rebuild(nd, &lines, quote, |_, _, l| l.to_vec());
    Ok(())
}

/// `wordwrap.WrapString`: breaks at white space so lines fit in `lim` characters.
fn word_wrap(s: &str, lim: u64) -> String {
    let mut buf = String::with_capacity(s.len());
    let mut current: u64 = 0;
    let (mut word, mut space) = (String::new(), String::new());
    let (mut word_len, mut space_len): (u64, u64) = (0, 0);
    for ch in s.chars() {
        if ch == '\n' {
            if word.is_empty() {
                if current + space_len <= lim {
                    buf.push_str(&space);
                }
                space.clear();
                space_len = 0;
            } else {
                buf.push_str(&space);
                space.clear();
                space_len = 0;
                buf.push_str(&word);
                word.clear();
                word_len = 0;
            }
            buf.push(ch);
            current = 0;
        } else if ch.is_whitespace() && ch != '\u{a0}' {
            if space.is_empty() || !word.is_empty() {
                current += space_len + word_len;
                buf.push_str(&space);
                space.clear();
                space_len = 0;
                buf.push_str(&word);
                word.clear();
                word_len = 0;
            }
            space.push(ch);
            space_len += 1;
        } else {
            word.push(ch);
            word_len += 1;
            if current + word_len + space_len > lim && word_len < lim {
                buf.push('\n');
                current = 0;
                space.clear();
                space_len = 0;
            }
        }
    }
    if word.is_empty() {
        if current + space_len <= lim {
            buf.push_str(&space);
        }
    } else {
        buf.push_str(&space);
        buf.push_str(&word);
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::super::parse::parse;

    #[test]
    fn wraps_strings() {
        let n = parse(b"# txtpbfmt: wrap_strings_at_column=20\na: \"one two three four five\"\n")
            .unwrap();
        let vals: Vec<_> = n[0].values.iter().map(|v| v.value.as_str()).collect();
        assert_eq!(vals, ["\"one two three \"", "\"four five\""]);
        let n = parse(b"# txtpbfmt: wrap_strings_after_newlines\na: \"x\\ny\\nz\"\n").unwrap();
        assert_eq!(n[0].values.len(), 3);
    }
}
