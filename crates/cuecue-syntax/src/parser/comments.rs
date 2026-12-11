//! Groups comments and attaches them to declarations, after parsing (cheap: nothing is done
//! for files without comments).
//!
//! Like Go: adjacent comments with no blank line between them form a group; a group on the same
//! line as the end of a declaration (optionally followed by `,`) is its line comment; a group
//! ending on the line right before a declaration is its doc comment.

use crate::ast::{Ast, CommentGroup, CommentKind, DeclId, Slice};
use crate::{SourceMap, Span};
use std::collections::HashMap;

pub(super) fn attach(ast: &mut Ast, src: &str, comments: &[Span]) {
    if comments.is_empty() {
        return;
    }
    let map = SourceMap::new(src);
    let line = |off: u32| map.line_col(off).line;

    // Outermost declaration starting / ending at each offset.
    let mut starts: HashMap<u32, (DeclId, u32)> = HashMap::new();
    let mut ends: HashMap<u32, (DeclId, u32)> = HashMap::new();
    for (i, d) in ast.decls.iter().enumerate() {
        let span = ast.decl_span(d);
        #[allow(clippy::cast_possible_truncation)]
        let id = DeclId(i as u32);
        let len = span.end - span.start;
        for (m, k) in [(&mut starts, span.start), (&mut ends, span.end)] {
            let e = m.entry(k).or_insert((id, len));
            if len > e.1 {
                *e = (id, len);
            }
        }
    }

    let bytes = src.as_bytes();
    let mut i = 0;
    while i < comments.len() {
        let first = comments[i];
        // A comment after code on its line is a group of its own.
        let prev = prev_code_end(bytes, first.start);
        let mut j = i + 1;
        if prev.is_none() {
            while j < comments.len()
                && line(comments[j].start) == line(comments[j - 1].start) + 1
                && prev_code_end(bytes, comments[j].start).is_none()
            {
                j += 1;
            }
        }
        let last = comments[j - 1];
        let (kind, decl) = if let Some(p) = prev {
            match ends.get(&p) {
                Some(&(d, _)) => (CommentKind::Line, Some(d)),
                None => (CommentKind::Free, None),
            }
        } else {
            let next = next_code_start(bytes, last.end);
            match next.and_then(|n| starts.get(&n).map(|&(d, _)| (n, d))) {
                Some((n, d)) if line(n) == line(last.start) + 1 => (CommentKind::Doc, Some(d)),
                _ => (CommentKind::Free, None),
            }
        };
        #[allow(clippy::cast_possible_truncation)]
        let start = ast.spans.len() as u32;
        ast.spans.extend_from_slice(&comments[i..j]);
        #[allow(clippy::cast_possible_truncation)]
        let g = ast.comment_groups.len() as u32;
        ast.comment_groups.push(CommentGroup {
            span: Span::new(first.start, last.end),
            #[allow(clippy::cast_possible_truncation)]
            comments: Slice::new(start, (j - i) as u32),
            kind,
            decl,
        });
        if let Some(d) = decl {
            ast.comment_index.push((d, g));
        }
        i = j;
    }
    ast.comment_index.sort_unstable();
}

/// End of the code before `off` on the same line (skipping one `,`), if any.
fn prev_code_end(b: &[u8], off: u32) -> Option<u32> {
    let mut i = off as usize;
    let skip_ws = |i: &mut usize| {
        while *i > 0 && matches!(b[*i - 1], b' ' | b'\t' | b'\r') {
            *i -= 1;
        }
    };
    skip_ws(&mut i);
    if i == 0 || b[i - 1] == b'\n' {
        return None;
    }
    if b[i - 1] == b',' {
        i -= 1;
        skip_ws(&mut i);
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(i as u32)
}

fn next_code_start(b: &[u8], off: u32) -> Option<u32> {
    let i = off as usize
        + b.get(off as usize..)?
            .iter()
            .position(|c| !c.is_ascii_whitespace())?;
    #[allow(clippy::cast_possible_truncation)]
    Some(i as u32)
}

#[cfg(test)]
mod tests {
    use crate::{CommentKind, Decl, FileId, parse_file};

    #[test]
    fn attachment() {
        let src = "// file\n\n// doc a\n// more\na: 1 // line a\nb: {\n\t// doc c\n\tc: 2, // line c\n}\n// free\n";
        let r = parse_file(src, FileId(0));
        assert_eq!(r.diagnostics, []);
        let ast = &r.ast;
        let kinds: Vec<_> = ast
            .comments()
            .iter()
            .map(|g| (g.kind, g.span.text(src)))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (CommentKind::Free, "// file"),
                (CommentKind::Doc, "// doc a\n// more"),
                (CommentKind::Line, "// line a"),
                (CommentKind::Doc, "// doc c"),
                (CommentKind::Line, "// line c"),
                (CommentKind::Free, "// free"),
            ]
        );
        let mut ids = ast.file.decls.ids();
        let (Some(a), Some(b)) = (ids.next(), ids.next()) else {
            unreachable!("two decls")
        };
        let doc = ast.doc_comment(a).map(|g| g.comments);
        assert_eq!(doc.map(|s| s.len), Some(2));
        assert!(ast.line_comment(a).is_some());
        let Decl::Field(b) = ast.decl(b) else {
            unreachable!("b is a field")
        };
        let crate::ExprKind::Struct { decls, .. } = ast[b.value].kind else {
            unreachable!("struct")
        };
        let c = decls.ids().next().unwrap_or(crate::DeclId(0));
        assert_eq!(
            ast.doc_comment(c).map(|g| g.span.text(src)),
            Some("// doc c")
        );
    }
}
