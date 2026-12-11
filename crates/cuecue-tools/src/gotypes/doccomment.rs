//! `go/printer`'s `formatDocComment`: a top-level `//` doc comment parsed and printed again
//! as `go/doc/comment` does (`Parser.Parse`, `Printer.Comment`).

use std::fmt::Write as _;

use crate::go::unicode;

/// A block of a doc comment.
enum Block {
    Para(String),
    Heading(String),
    Code(String),
    List {
        items: Vec<(String, Vec<String>)>,
        force_before: bool,
        force_between: bool,
    },
}

struct LinkDef {
    text: String,
    url: String,
    used: bool,
}

/// Go's `formatDocComment` for a list of `//` lines.
pub(crate) fn format(list: &[String]) -> Vec<String> {
    let mut text = String::new();
    let mut directives = Vec::new();
    for c in list {
        let Some(after) = c.strip_prefix("//") else {
            return list.to_vec();
        };
        if is_directive(after) {
            directives.push(c.clone());
            continue;
        }
        text.push_str(after.strip_prefix(' ').unwrap_or(after));
        text.push('\n');
    }
    if text.is_empty() {
        return list.to_vec();
    }
    let printed = comment(&text);
    let mut out: Vec<String> = Vec::new();
    let mut rest = printed.as_str();
    while !rest.is_empty() {
        let (line, r) = rest.split_once('\n').unwrap_or((rest, ""));
        rest = r;
        out.push(if line.is_empty() {
            "//".to_owned()
        } else if line.starts_with('\t') {
            format!("//{line}")
        } else {
            format!("// {line}")
        });
    }
    if !directives.is_empty() {
        out.push("//".to_owned());
        out.extend(directives);
    }
    out
}

fn is_directive(c: &str) -> bool {
    if c.starts_with("line ") || c.starts_with("extern ") || c.starts_with("export ") {
        return true;
    }
    let b = c.as_bytes();
    let Some(colon) = c.find(':') else {
        return false;
    };
    if colon == 0 || colon + 1 >= b.len() {
        return false;
    }
    (0..=colon + 1)
        .filter(|&i| i != colon)
        .all(|i| b[i].is_ascii_lowercase() || b[i].is_ascii_digit())
}

/// `Parser.Parse` then `Printer.Comment`.
fn comment(text: &str) -> String {
    let lines = unindent(text.split('\n').map(ToOwned::to_owned).collect());
    let mut blocks = Vec::new();
    let mut links: Vec<LinkDef> = Vec::new();
    let mut prev_end = 0;
    for (start, end, kind) in parse_spans(&lines) {
        let ls = &lines[start..end];
        let b = match kind {
            Span::List => Some(list(ls, prev_end < start, &mut links)),
            Span::Code => {
                let mut body = unindent(ls.to_vec());
                body.push(String::new());
                Some(Block::Code(body.join("\n")))
            }
            Span::OldHeading => Some(Block::Heading(ls[0].trim().to_owned())),
            Span::Heading => Some(Block::Heading(ls[0][1..].trim().to_owned())),
            Span::Para => paragraph(ls, &mut links).map(Block::Para),
        };
        blocks.extend(b);
        prev_end = end;
    }
    // Inline text: links mark their definitions used.
    let mut texts: Vec<Vec<String>> = Vec::new();
    for b in &blocks {
        texts.push(match b {
            Block::Para(t) => vec![linked_text(t, &mut links)],
            Block::List { items, .. } => items
                .iter()
                .flat_map(|(_, ps)| ps.iter())
                .map(|p| linked_text(p, &mut links))
                .collect(),
            _ => Vec::new(),
        });
    }

    let mut out = String::new();
    for (i, (b, t)) in blocks.iter().zip(&texts).enumerate() {
        if i > 0 && blank_before(b) {
            out.push('\n');
        }
        match b {
            Block::Para(_) => {
                out.push_str(&t[0]);
                out.push('\n');
            }
            Block::Heading(h) => {
                out.push_str("# ");
                out.push_str(h);
                out.push('\n');
            }
            Block::Code(c) => {
                let mut md = c.as_str();
                while !md.is_empty() {
                    let (line, r) = md.split_once('\n').unwrap_or((md, ""));
                    md = r;
                    if !line.is_empty() {
                        out.push('\t');
                        out.push_str(line);
                    }
                    out.push('\n');
                }
            }
            Block::List { items, .. } => {
                let loose = blank_between(b);
                let mut k = 0;
                for (n, (num, paras)) in items.iter().enumerate() {
                    if n > 0 && loose {
                        out.push('\n');
                    }
                    out.push(' ');
                    if num.is_empty() {
                        out.push_str(" - ");
                    } else {
                        out.push_str(num);
                        out.push_str(". ");
                    }
                    for j in 0..paras.len() {
                        if j > 0 {
                            out.push_str("\n    ");
                        }
                        out.push_str(&t[k].replace('\n', "\n    "));
                        out.push('\n');
                        k += 1;
                    }
                }
            }
        }
    }
    for used in [true, false] {
        let mut first = true;
        for d in links.iter().filter(|d| d.used == used) {
            if first {
                out.push('\n');
                first = false;
            }
            let _ = writeln!(out, "[{}]: {}", d.text, d.url);
        }
    }
    out
}

fn blank_between(b: &Block) -> bool {
    match b {
        Block::List {
            items,
            force_between,
            ..
        } => *force_between || items.iter().any(|(_, c)| c.len() != 1),
        _ => false,
    }
}

fn blank_before(b: &Block) -> bool {
    match b {
        Block::List { force_before, .. } => *force_before || blank_between(b),
        _ => true,
    }
}

#[derive(Clone, Copy)]
enum Span {
    Code,
    Heading,
    List,
    OldHeading,
    Para,
}

fn indented(l: &str) -> bool {
    l.starts_with(' ') || l.starts_with('\t')
}

fn leading_space(s: &str) -> &str {
    &s[..s.len() - s.trim_start_matches([' ', '\t']).len()]
}

fn unindent(mut lines: Vec<String>) -> Vec<String> {
    let blank = |s: &str| s.is_empty() || s == "\n";
    while lines.first().is_some_and(|l| blank(l)) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| blank(l)) {
        lines.pop();
    }
    if lines.is_empty() {
        return lines;
    }
    let mut prefix = leading_space(&lines[0]).to_owned();
    for l in &lines[1..] {
        if !blank(l) {
            let ls = leading_space(l);
            let n = prefix
                .bytes()
                .zip(ls.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            prefix.truncate(n);
        }
    }
    let mut out: Vec<String> = lines
        .iter()
        .map(|l| {
            let l = l.strip_prefix(prefix.as_str()).unwrap_or(l);
            if l.trim().is_empty() {
                String::new()
            } else {
                l.to_owned()
            }
        })
        .collect();
    while out.first().is_some_and(String::is_empty) {
        out.remove(0);
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

fn parse_spans(lines: &[String]) -> Vec<(usize, usize, Span)> {
    let mut spans = Vec::new();
    let mut i = 0;
    let mut force_indent = 0;
    'spans: loop {
        while i < lines.len() && lines[i].is_empty() {
            i += 1;
        }
        if i >= lines.len() {
            break;
        }
        let start = i;
        let end;
        let kind;
        if i < force_indent || indented(&lines[i]) {
            let mut unindented_list_ok = is_list(&lines[i]) && i < force_indent;
            i += 1;
            while i < lines.len()
                && (lines[i].is_empty()
                    || i < force_indent
                    || indented(&lines[i])
                    || (unindented_list_ok && is_list(&lines[i])))
            {
                if lines[i].is_empty() {
                    unindented_list_ok = false;
                }
                i += 1;
            }
            let mut e = i;
            while e > start && lines[e - 1].is_empty() {
                e -= 1;
            }
            if e < lines.len() && lines[e].starts_with('}') {
                e += 1;
            }
            end = e;
            kind = if is_list(&lines[start]) {
                Span::List
            } else {
                Span::Code
            };
        } else {
            i += 1;
            while i < lines.len() && !lines[i].is_empty() && !indented(&lines[i]) {
                i += 1;
            }
            let mut e = i;
            if i < lines.len() && !lines[i].is_empty() && !is_list(&lines[i]) {
                if is_list(&lines[i - 1]) {
                    force_indent = e;
                    e -= 1;
                    while e > start && is_list(&lines[e - 1]) {
                        e -= 1;
                    }
                } else if lines[i - 1].ends_with('{') || lines[i - 1].ends_with('\\') {
                    force_indent = e;
                    e -= 1;
                }
                if start == e && force_indent > start {
                    i = start;
                    continue 'spans;
                }
            }
            end = e;
            kind = if end - start == 1 && is_heading(&lines[start]) {
                Span::Heading
            } else if end - start == 1 && is_old_heading(&lines[start], lines, start) {
                Span::OldHeading
            } else {
                Span::Para
            };
        }
        spans.push((start, end, kind));
        i = end;
    }
    spans
}

fn is_heading(l: &str) -> bool {
    let b = l.as_bytes();
    b.len() >= 2 && b[0] == b'#' && (b[1] == b' ' || b[1] == b'\t') && l.trim() != "#"
}

fn is_old_heading(line: &str, all: &[String], off: usize) -> bool {
    if off == 0
        || !all[off - 1].is_empty()
        || off + 2 >= all.len()
        || !all[off + 1].is_empty()
        || !leading_space(&all[off + 2]).is_empty()
    {
        return false;
    }
    let line = line.trim();
    let Some(first) = line.chars().next() else {
        return false;
    };
    if !first.is_alphabetic() || !first.is_uppercase() {
        return false;
    }
    let last = line.chars().next_back().unwrap_or(' ');
    if !last.is_alphabetic() && !last.is_numeric() {
        return false;
    }
    if line.contains([
        ';', ':', '!', '?', '+', '*', '/', '=', '[', ']', '{', '}', '_', '^', '°', '&', '§', '~',
        '%', '#', '@', '<', '"', '>', '\\',
    ]) {
        return false;
    }
    let mut b = line;
    while let Some((_, r)) = b.split_once('\'') {
        if r != "s" && !r.starts_with("s ") {
            return false;
        }
        b = r;
    }
    let mut b = line;
    while let Some((_, r)) = b.split_once('.') {
        if r.is_empty() || r.starts_with(' ') {
            return false;
        }
        b = r;
    }
    true
}

fn paragraph(lines: &[String], links: &mut Vec<LinkDef>) -> Option<String> {
    let defs: Option<Vec<LinkDef>> = lines.iter().map(|l| parse_link(l)).collect();
    match defs {
        Some(defs) => {
            links.extend(defs);
            None
        }
        None => Some(lines.join("\n")),
    }
}

fn parse_link(line: &str) -> Option<LinkDef> {
    if !line.starts_with('[') {
        return None;
    }
    let i = line.find("]:")?;
    let b = line.as_bytes();
    if i + 3 >= b.len() || (b[i + 2] != b' ' && b[i + 2] != b'\t') {
        return None;
    }
    let text = line[1..i].to_owned();
    let url = line[i + 3..].trim().to_owned();
    let j = url.find("://")?;
    if !is_scheme(&url[..j]) {
        return None;
    }
    Some(LinkDef {
        text,
        url,
        used: false,
    })
}

fn list(lines: &[String], force_before: bool, links: &mut Vec<LinkDef>) -> Block {
    let num = list_marker(&lines[0]).map_or_else(String::new, |m| m.0);
    let mut items: Vec<(String, Vec<String>)> = Vec::new();
    let mut force_between = false;
    let mut text: Vec<String> = Vec::new();
    let mut flush = |items: &mut Vec<(String, Vec<String>)>, text: &mut Vec<String>| {
        if let Some(item) = items.last_mut()
            && let Some(p) = paragraph(text, links)
        {
            item.1.push(p);
        }
        text.clear();
    };
    for line in lines {
        let mut line = line.as_str();
        if let Some((n, after)) = list_marker(line)
            && n.is_empty() == num.is_empty()
        {
            flush(&mut items, &mut text);
            items.push((n, Vec::new()));
            line = after;
        }
        let line = line.trim();
        if line.is_empty() {
            force_between = true;
            flush(&mut items, &mut text);
            continue;
        }
        text.push(line.to_owned());
    }
    flush(&mut items, &mut text);
    Block::List {
        items,
        force_before,
        force_between,
    }
}

fn list_marker(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    let first = line.chars().next()?;
    let (num, rest) = if matches!(first, '•' | '*' | '+' | '-') {
        (String::new(), &line[first.len_utf8()..])
    } else if first.is_ascii_digit() {
        let b = line.as_bytes();
        let mut n = 1;
        while n < b.len() && b[n].is_ascii_digit() {
            n += 1;
        }
        if n >= b.len() || (b[n] != b'.' && b[n] != b')') {
            return None;
        }
        (line[..n].to_owned(), &line[n + 1..])
    } else {
        return None;
    };
    if !indented(rest) || rest.trim().is_empty() {
        return None;
    }
    Some((num, rest))
}

fn is_list(l: &str) -> bool {
    list_marker(l).is_some()
}

/// `parseLinkedText` and the printing of its result: links to definitions print as
/// `[text]` and mark them used; other text converts old-style quotes.
/// Go's `parseLinkedText` as printed: `[text]` of a used link definition or a doc link
/// keeps its brackets around the text parsed without auto-links.
fn linked_text(text: &str, links: &mut [LinkDef]) -> String {
    let b = text.as_bytes();
    let mut out = String::new();
    let mut wrote = 0;
    let mut start: Option<usize> = None;
    let mut buf: Vec<u8> = Vec::new();
    for i in 0..b.len() {
        let c = if matches!(b[i], b'\n' | b'\t') {
            b' '
        } else {
            b[i]
        };
        match c {
            b'[' => start = Some(i),
            b']' => {
                if let Some(s) = start {
                    let key = String::from_utf8_lossy(&buf).into_owned();
                    let def = links.iter_mut().find(|d| d.text == key);
                    let found = def.is_some();
                    if let Some(d) = def {
                        d.used = true;
                    }
                    if found || doc_link(&text[s + 1..i], &text[..s], &text[i + 1..]) {
                        out.push_str(&plain_text(&text[wrote..s], true));
                        out.push('[');
                        out.push_str(&plain_text(&text[s + 1..i], false));
                        out.push(']');
                        wrote = i + 1;
                    }
                }
                start = None;
                buf.clear();
            }
            _ => {}
        }
        if let Some(s) = start
            && i != s
        {
            buf.push(c);
        }
    }
    out.push_str(&plain_text(&text[wrote..], true));
    out
}

/// `parseText` as printed: doubled backquotes and single quotes become curly quotes,
/// except within URLs.
fn plain_text(s: &str, auto_link: bool) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut wrote = 0;
    let mut i = 0;
    while i < b.len() {
        let t = &s[i..];
        if auto_link {
            if let Some(url) = auto_url(t) {
                i += url.len();
                continue;
            }
            let id = ident_len(t);
            if id > 0 {
                i += id;
                continue;
            }
        }
        if t.starts_with("``") {
            if t.as_bytes().get(2) == Some(&b'`') {
                i += 3;
                while i < b.len() && b[i] == b'`' {
                    i += 1;
                }
                continue;
            }
            out.push_str(&s[wrote..i]);
            out.push('“');
            i += 2;
            wrote = i;
        } else if t.starts_with("''") {
            out.push_str(&s[wrote..i]);
            out.push('”');
            i += 2;
            wrote = i;
        } else {
            i += t.chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push_str(&s[wrote..]);
    out
}

/// Go's `docLink`, with go/printer's parser: no `LookupPackage` and a `lookupSym` that
/// finds nothing. Doc links must be preceded and followed by punctuation, spaces, tabs,
/// or the start or end of the text.
fn doc_link(text: &str, before: &str, after: &str) -> bool {
    let sep =
        |r: Option<char>| r.is_none_or(|r| unicode::is_punct(r) || matches!(r, ' ' | '\t' | '\n'));
    if !sep(before.chars().next_back()) || !sep(after.chars().next()) {
        return false;
    }
    let text = text.strip_prefix('*').unwrap_or(text);
    let (mut pkg, name) = split_doc_name(text);
    if name.is_some() {
        pkg = split_doc_name(pkg).0;
    }
    if pkg.is_empty() {
        // lookupSym reports no symbols.
        return false;
    }
    lookup_pkg(pkg)
}

/// Go's `splitDocName`: `before.Name` with a capitalized Go identifier `Name`.
fn split_doc_name(text: &str) -> (&str, Option<&str>) {
    let i = text.rfind('.');
    let name = &text[i.map_or(0, |i| i + 1)..];
    if !is_name(name) {
        return (text, None);
    }
    (i.map_or("", |i| &text[..i]), Some(name))
}

/// Go's `isName`: a capitalized Go identifier.
fn is_name(s: &str) -> bool {
    !s.is_empty() && ident_len(s) == s.len() && s.chars().next().is_some_and(unicode::is_upper)
}

/// Go's `lookupPkg` without `LookupPackage`: a valid full import path, or a standard
/// library package with a single-element import path.
fn lookup_pkg(pkg: &str) -> bool {
    if pkg.contains('/') {
        return valid_import_path(pkg);
    }
    STD_PKGS.binary_search(&pkg).is_ok()
}

/// Go's `stdPkgs` (go/doc/comment/std.go, Go 1.27.4).
const STD_PKGS: &[&str] = &[
    "bufio", "bytes", "cmp", "context", "crypto", "embed", "encoding", "errors", "expvar", "flag",
    "fmt", "hash", "html", "image", "io", "iter", "log", "maps", "math", "mime", "net", "os",
    "path", "plugin", "reflect", "regexp", "runtime", "slices", "sort", "strconv", "strings",
    "structs", "sync", "syscall", "testing", "time", "unicode", "unique", "unsafe", "uuid", "weak",
];

/// Go's `validImportPath`.
fn valid_import_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('-') || path.contains("//") || path.ends_with('/') {
        return false;
    }
    path.split('/').all(|elem| {
        !elem.is_empty()
            && !elem.starts_with('.')
            && !elem.ends_with('.')
            && elem
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'~' | b'_' | b'+'))
    })
}

/// Go's `ident`: the length of the `[\pL_][\pL_0-9]*` prefix of `s`.
fn ident_len(s: &str) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        let ok = if c.is_ascii() {
            c.is_ascii_alphanumeric() || c == '_'
        } else {
            unicode::is_letter(c)
        };
        if !ok || (i == 0 && c.is_ascii_digit()) {
            break;
        }
        n = i + c.len_utf8();
    }
    n
}

fn is_scheme(s: &str) -> bool {
    matches!(
        s,
        "file" | "ftp" | "gopher" | "http" | "https" | "mailto" | "nntp"
    )
}

fn is_host(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'@' | b'-' | b'.' | b'[' | b']' | b':')
}

fn is_punct(c: u8) -> bool {
    matches!(c, b'.' | b',' | b':' | b';' | b'?' | b'!')
}

fn is_path(c: u8) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'$' | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b'&'
                | b'#'
                | b'='
                | b'@'
                | b'~'
                | b'_'
                | b'/'
                | b'-'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'%'
        )
}

fn auto_url(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.len() < 7 {
        return None;
    }
    let mut i = (3..=6).find(|&k| b[k] == b':')?;
    if i + 3 > b.len() || &s[i..i + 3] != "://" || !is_scheme(&s[..i]) {
        return None;
    }
    i += 3;
    if i >= b.len() || !is_host(b[i]) || is_punct(b[i]) {
        return None;
    }
    i += 1;
    let mut end = i;
    while i < b.len() && is_host(b[i]) {
        if !is_punct(b[i]) {
            end = i + 1;
        }
        i += 1;
    }
    i = end;
    let mut stk: Vec<u8> = Vec::new();
    end = i;
    while i < b.len() {
        if is_punct(b[i]) {
            i += 1;
            continue;
        }
        if !is_path(b[i]) {
            break;
        }
        match b[i] {
            b'(' => stk.push(b')'),
            b'{' => stk.push(b'}'),
            b'[' => stk.push(b']'),
            b')' | b'}' | b']' => {
                if stk.last() != Some(&b[i]) {
                    break;
                }
                stk.pop();
            }
            _ => {}
        }
        if stk.is_empty() {
            end = i + 1;
        }
        i += 1;
    }
    Some(&s[..end])
}

#[cfg(test)]
mod tests {
    #[test]
    fn reformats_like_gofmt() {
        let lines: Vec<String> = [
            "//foo bar",
            "//   indented code",
            "//",
            "//",
            "// - item",
            "//  * x",
            "// end",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            super::format(&lines),
            [
                "// foo bar",
                "//",
                "//\tindented code",
                "//",
                "// - item",
                "//   - x",
                "//",
                "// end",
            ]
        );
    }

    #[test]
    fn doc_links_end_urls() {
        let lines = vec![
            "// http://x.com/[io.Reader]'' and http://x.com/[Foo]'' and [a/b.C]'' [a//b.C]''"
                .to_owned(),
        ];
        assert_eq!(
            super::format(&lines),
            ["// http://x.com/[io.Reader]” and http://x.com/[Foo]'' and [a/b.C]” [a//b.C]”"]
        );
    }
}
