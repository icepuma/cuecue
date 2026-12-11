//! Go's `go/format` (`Source`, `Node`), with `ast.SortImports` it calls.

use super::ast::{self, Cg, CommentGroup, Decl, Expr, Spec};
use super::parser;
use super::printer::{self, Config, Node};
use super::scanner::ErrorList;
use super::token::{self, NO_POS, Pos, Token};

const CONFIG: Config = Config {
    mode: printer::USE_SPACES | printer::TAB_INDENT | printer::NORMALIZE_NUMBERS,
    tabwidth: 8,
    indent: 0,
};

const PARSER_MODE: u32 = parser::PARSE_COMMENTS | parser::SKIP_OBJECT_RESOLUTION;

/// How a fragment parsed inside a wrapper is cut out of the printed wrapper again.
#[derive(Clone, Copy)]
enum SourceAdj {
    Decls,
    Stmts,
}

/// `format.Source`.
pub(crate) fn source(src: &[u8]) -> Result<Vec<u8>, ErrorList> {
    let (mut file, mut tf, adj, indent_adj) = parse(src)?;
    if adj.is_none() {
        sort_imports(&mut tf, &mut file);
    }
    let Some(adj) = adj else {
        return Ok(printer::fprint(
            CONFIG,
            &tf,
            &file.comments,
            Node::File(&file),
        ));
    };
    let is_space = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    let (mut i, mut j) = (0, 0);
    while j < src.len() && is_space(src[j]) {
        if src[j] == b'\n' {
            i = j + 1;
        }
        j += 1;
    }
    let mut res = src[..i].to_vec();
    let mut indent: isize = 0;
    let mut has_space = false;
    for &b in &src[i..j] {
        match b {
            b' ' => has_space = true,
            b'\t' => indent += 1,
            _ => {}
        }
    }
    if indent == 0 && has_space {
        indent = 1;
    }
    res.extend(std::iter::repeat_n(
        b'\t',
        usize::try_from(indent).unwrap_or(0),
    ));
    let cfg_indent = indent + indent_adj;
    let cfg = Config {
        indent: usize::try_from(cfg_indent).unwrap_or(0),
        ..CONFIG
    };
    let buf = printer::fprint(cfg, &tf, &file.comments, Node::File(&file));
    let out = match adj {
        SourceAdj::Decls => {
            let n = usize::try_from(cfg_indent).unwrap_or(0) + "package p\n".len();
            trim_space(&buf[n.min(buf.len())..])
        }
        SourceAdj::Stmts => {
            let n = 2 * usize::try_from(cfg_indent.max(0)).unwrap_or(0)
                + "package p\n\nfunc _() {".len();
            let s = &buf[n.min(buf.len())..];
            trim_space(&s[..s.len().saturating_sub("}\n".len())])
        }
    };
    if out.is_empty() {
        return Ok(src.to_vec());
    }
    res.extend_from_slice(out);
    let mut i = src.len();
    while i > 0 && is_space(src[i - 1]) {
        i -= 1;
    }
    res.extend_from_slice(&src[i..]);
    Ok(res)
}

/// `bytes.TrimSpace` for the ASCII white space go/printer emits.
fn trim_space(b: &[u8]) -> &[u8] {
    let is = |c: &u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let start = b.iter().position(|c| !is(c)).unwrap_or(b.len());
    let end = b.iter().rposition(|c| !is(c)).map_or(start, |e| e + 1);
    &b[start..end]
}

type Parsed = (ast::File, token::File, Option<SourceAdj>, isize);

/// go/format's `parse` with `fragmentOk`.
fn parse(src: &[u8]) -> Result<Parsed, ErrorList> {
    let (file, tf, err) = parser::parse_file("", src, PARSER_MODE);
    let Some(err) = err else {
        return Ok((file.expect("parsed file"), tf, None, 0));
    };
    if !err.to_string().contains("expected 'package'") {
        return Err(err);
    }
    let mut psrc = b"package p;".to_vec();
    psrc.extend_from_slice(src);
    let (file, tf, err) = parser::parse_file("", &psrc, PARSER_MODE);
    let Some(err) = err else {
        return Ok((file.expect("parsed file"), tf, Some(SourceAdj::Decls), 0));
    };
    if !err.to_string().contains("expected declaration") {
        return Err(err);
    }
    let mut fsrc = b"package p; func _() {".to_vec();
    fsrc.extend_from_slice(src);
    fsrc.extend_from_slice(b"\n\n}");
    let (file, tf, err) = parser::parse_file("", &fsrc, PARSER_MODE);
    match err {
        None => Ok((file.expect("parsed file"), tf, Some(SourceAdj::Stmts), -1)),
        Some(err) => Err(err),
    }
}

/// `format.Node` of an expression whose positions are in `file`.
pub(crate) fn node_expr(file: &token::File, x: &Expr) -> Vec<u8> {
    printer::fprint(CONFIG, file, &[], Node::Expr(x))
}

/// `ast.SortImports`.
pub(crate) fn sort_imports(tf: &mut token::File, f: &mut ast::File) {
    for di in 0..f.decls.len() {
        let Decl::Gen {
            tok,
            lparen,
            specs,
            rparen,
            ..
        } = &mut f.decls[di]
        else {
            break;
        };
        if *tok != Token::Import {
            break;
        }
        if *lparen == NO_POS {
            continue;
        }
        let rparen = *rparen;
        let all = std::mem::take(specs);
        let mut out = Vec::with_capacity(all.len());
        let mut i = 0;
        for j in 0..all.len() {
            if j > i && tf.line_for(all[j].pos()) > 1 + tf.line_for(all[j - 1].end()) {
                out.extend(sort_specs(tf, &mut f.comments, rparen, all[i..j].to_vec()));
                i = j;
            }
        }
        out.extend(sort_specs(tf, &mut f.comments, rparen, all[i..].to_vec()));
        if let Some(last) = out.last() {
            let last_line = tf.line_for(last.pos());
            let mut rparen_line = tf.line_for(rparen);
            while rparen_line > last_line + 1 {
                rparen_line -= 1;
                tf.merge_line(rparen_line);
            }
        }
        if let Decl::Gen { specs, .. } = &mut f.decls[di] {
            *specs = out;
        }
    }
}

fn import_path(s: &Spec) -> String {
    let Spec::Import { path, .. } = s else {
        return String::new();
    };
    super::strconv::unquote(path.value.as_bytes())
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default()
}

fn import_name(s: &Spec) -> &str {
    match s {
        Spec::Import { name: Some(n), .. } => &n.name,
        _ => "",
    }
}

fn import_comment_cg(s: &Spec) -> Cg {
    match s {
        Spec::Import { comment, .. } => *comment,
        _ => None,
    }
}

/// `CommentGroup.Text`.
fn comment_text(g: &CommentGroup) -> String {
    let mut lines: Vec<String> = Vec::new();
    for c in &g.list {
        let mut t = c.text.as_str();
        match t.as_bytes()[1] {
            b'/' => {
                t = &t[2..];
                if let Some(r) = t.strip_prefix(' ') {
                    t = r;
                } else if !t.is_empty() && super::doc_comment::is_directive(t) {
                    continue;
                }
            }
            b'*' => t = &t[2..t.len() - 2],
            _ => {}
        }
        for l in t.split('\n') {
            lines.push(l.trim_end_matches([' ', '\t', '\n', '\r']).to_owned());
        }
    }
    let mut n = 0;
    for k in 0..lines.len() {
        if !lines[k].is_empty() || (n > 0 && !lines[n - 1].is_empty()) {
            lines.swap(n, k);
            n += 1;
        }
    }
    lines.truncate(n);
    if n > 0 && !lines[n - 1].is_empty() {
        lines.push(String::new());
    }
    lines.join("\n")
}

fn sort_specs(
    tf: &mut token::File,
    comments: &mut [CommentGroup],
    rparen: Pos,
    specs: Vec<Spec>,
) -> Vec<Spec> {
    if specs.len() <= 1 {
        return specs;
    }
    let pos: Vec<(Pos, Pos)> = specs.iter().map(|s| (s.pos(), s.end())).collect();
    let beg_specs = pos[0].0;
    let end_specs = pos[pos.len() - 1].1;
    let beg = tf.line_start(tf.line_for(beg_specs));
    let end_line = tf.line_for(end_specs);
    let end = if end_line == tf.line_count() {
        end_specs
    } else {
        tf.line_start(end_line + 1)
    };
    let mut first = comments.len();
    let mut last: Option<usize> = None;
    for (i, g) in comments.iter().enumerate() {
        if g.end() >= end {
            break;
        }
        if beg <= g.pos() {
            first = first.min(i);
            last = Some(last.map_or(i, |l| l.max(i)));
        }
    }
    let range = last.map_or(0..0, |l| first..l + 1);
    // The comment groups of each spec (by its index in `specs`): whether they sit
    // left of it, and their index in `comments`.
    let mut import_comments: Vec<Vec<(bool, usize)>> = vec![Vec::new(); specs.len()];
    let mut spec_index = 0;
    for gi in range.clone() {
        let gpos = comments[gi].pos();
        while spec_index + 1 < specs.len() && pos[spec_index + 1].0 <= gpos {
            spec_index += 1;
        }
        let mut left = false;
        if spec_index == 0 && pos[spec_index].0 > gpos {
            left = true;
        } else if spec_index + 1 < specs.len()
            && tf.line_for(pos[spec_index].0) + 1 == tf.line_for(gpos)
        {
            spec_index += 1;
            left = true;
        }
        import_comments[spec_index].push((left, gi));
    }
    let comment_text_of =
        |s: &Spec| import_comment_cg(s).map_or_else(String::new, |i| comment_text(&comments[i]));
    let mut keyed: Vec<(usize, Spec)> = specs.into_iter().enumerate().collect();
    keyed.sort_by(|(_, a), (_, b)| {
        import_path(a)
            .cmp(&import_path(b))
            .then_with(|| import_name(a).cmp(import_name(b)))
            .then_with(|| comment_text_of(a).cmp(&comment_text_of(b)))
    });
    let mut deduped: Vec<(usize, Spec)> = Vec::with_capacity(keyed.len());
    let n = keyed.len();
    for (i, s) in keyed.iter().enumerate() {
        let collapse = i + 1 < n && {
            let next = &keyed[i + 1].1;
            import_path(next) == import_path(&s.1)
                && import_name(next) == import_name(&s.1)
                && import_comment_cg(&s.1).is_none()
        };
        if collapse {
            let l = tf.line_for(s.1.pos());
            if l != tf.line_for(rparen) {
                tf.merge_line(l);
            }
        } else {
            deduped.push(s.clone());
        }
    }
    let mut out = Vec::with_capacity(deduped.len());
    for (i, (orig, mut s)) in deduped.into_iter().enumerate() {
        if let Spec::Import {
            name,
            path,
            end_pos,
            ..
        } = &mut s
        {
            if let Some(n) = name {
                n.name_pos = pos[i].0;
            }
            let len = path.end() - path.value_pos;
            path.value_pos = pos[i].0;
            if path.value_end != NO_POS {
                path.value_end = pos[i].0 + len;
            }
            *end_pos = pos[i].1;
        }
        for &(left, gi) in &import_comments[orig] {
            for c in &mut comments[gi].list {
                c.slash = if left { pos[i].0 - 1 } else { pos[i].1 };
            }
        }
        out.push(s);
    }
    // Sorting the comment groups moves them in `comments`; the specs' groups move along.
    let mut order: Vec<usize> = range.clone().collect();
    order.sort_by_key(|&gi| comments[gi].pos());
    let sorted: Vec<CommentGroup> = order.iter().map(|&gi| comments[gi].clone()).collect();
    for (k, g) in sorted.into_iter().enumerate() {
        comments[range.start + k] = g;
    }
    let remap = |cg: &mut Cg| {
        if let Some(gi) = *cg
            && let Some(k) = order.iter().position(|&o| o == gi)
        {
            *cg = Some(range.start + k);
        }
    };
    for s in &mut out {
        if let Spec::Import { doc, comment, .. } = s {
            remap(doc);
            remap(comment);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats_like_gofmt() {
        let src = "package p\nimport (\n\"b\"\n\"a\" // c\n\"b\"\n)\n//go:build x\n// Doc  text\n//  code\ntype T struct{\nA int `j:\"a\"`\nLonger *T // c\n}\nvar x = 0X1P4\nfunc f() { if (T{}) == x { return } }\n";
        let want = "//go:build x\n\npackage p\n\nimport (\n\t\"a\" // c\n\t\"b\"\n)\n\n// Doc  text\n//\n//\tcode\n//\ntype T struct {\n\tA      int `j:\"a\"`\n\tLonger *T  // c\n}\n\nvar x = 0x1p4\n\nfunc f() {\n\tif (T{}) == x {\n\t\treturn\n\t}\n}\n";
        let got = super::source(src.as_bytes()).expect("formats");
        assert_eq!(String::from_utf8_lossy(&got), want);
        let err = super::source(b"package p\ntype T struct{ A 1 }\n").expect_err("invalid");
        assert_eq!(err.to_string(), "2:18: expected type, found 1");
    }
}
