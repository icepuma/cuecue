//! Layout normalisation before printing: a port of Go's `cue/format` `ASTStyle` (style.go).
//!
//! With `RelPos` on (the `cue fmt` default) it rewrites relative positions so declarations sit
//! on their own lines, struct bodies open after `{`, and doc comments separate sections. The
//! `--simplify` passes live in [`crate::simplify`].

use crate::tree::{Comment, Node, NodeId, Pos, RelPos, Tree};

pub(crate) const POS_DOC: i8 = 0;
pub(crate) const POS_TRAILING_MIN: i8 = 3;

/// Go's `ASTStyle`, restricted to what `cue fmt` uses.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Style {
    pub(crate) rel_pos: bool,
    pub(crate) simplify: bool,
}

pub(crate) fn apply(tree: &mut Tree<'_>, root: NodeId, style: Style) {
    let docs = if style.simplify {
        let d = crate::simplify::resolve_comments(tree, root);
        crate::simplify::labels(tree, root);
        d
    } else {
        crate::simplify::DocInfo::default()
    };
    if !style.rel_pos && !style.simplify {
        return;
    }
    let mut stack = vec![root];
    let mut kids = Vec::new();
    while let Some(n) = stack.pop() {
        visit(tree, n, style, &docs);
        kids.clear();
        kids.extend_from_slice(tree.comments(n));
        if !matches!(tree.node(n), Node::CommentGroup { .. }) {
            tree.children(n, &mut kids);
        }
        stack.extend(kids.iter().rev());
    }
}

fn visit(t: &mut Tree<'_>, n: NodeId, style: Style, docs: &crate::simplify::DocInfo) {
    merge_doc_comments(t, n);
    section_separate_doc_comments(t, n);
    match t.node(n) {
        Node::File { .. } => {
            if style.simplify {
                crate::simplify::merge_ellipsis_decls(t, n);
            }
            if style.rel_pos {
                let decls = decls_of(t, n);
                annotate_body(t, &decls, false, false, true);
            }
        }
        Node::Comprehension {
            value, fallback, ..
        } => {
            if style.rel_pos {
                let (value, fallback) = (*value, *fallback);
                if matches!(t.node(value), Node::Struct { .. }) {
                    break_comprehension_body(t, value);
                }
                if let Some(fb) = fallback
                    && let Node::Fallback { body, .. } = *t.node(fb)
                {
                    break_comprehension_body(t, body);
                }
            }
        }
        Node::Struct { .. } => {
            if style.simplify {
                crate::simplify::merge_ellipsis_decls(t, n);
            }
            if style.rel_pos {
                let Node::Struct { lbrace, elts, .. } = t.node_mut(n) else {
                    return;
                };
                let lbrace = *lbrace;
                // Lent out while the body is annotated, which only touches the elements.
                let elts = std::mem::take(elts);
                let raise = annotate_body(t, &elts, lbrace.is_valid(), false, false);
                if let Node::Struct { elts: e, .. } = t.node_mut(n) {
                    *e = elts;
                }
                if raise {
                    raise_rbrace(t, n);
                }
            }
        }
        Node::Field(_) => {
            if style.simplify {
                crate::simplify::inline_struct_value(t, n, docs);
            }
        }
        Node::ImportDecl { .. } => {
            if style.rel_pos {
                annotate_import(t, n);
            }
        }
        Node::Interpolation { .. } if style.rel_pos => {
            annotate_interpolation(t, n);
        }
        _ => {}
    }
}

fn decls_of(t: &Tree<'_>, n: NodeId) -> Vec<NodeId> {
    match t.node(n) {
        Node::File { decls } => decls.clone(),
        Node::Struct { elts, .. } => elts.clone(),
        _ => Vec::new(),
    }
}

fn raise_rbrace(t: &mut Tree<'_>, s: NodeId) {
    if let Node::Struct { rbrace, .. } = t.node_mut(s)
        && rbrace.rel() < RelPos::Newline
    {
        *rbrace = rbrace.with_rel(RelPos::Newline);
    }
}

fn annotate_interpolation(t: &mut Tree<'_>, x: NodeId) {
    let Node::Interpolation { elts } = t.node(x) else {
        return;
    };
    let elts = elts.clone();
    let multi = elts.iter().any(|&e| {
        matches!(t.node(e), Node::BasicLit { kind: cuecue_syntax::lexer::TokenKind::String, value, .. }
            if t.text(*value).contains('\n'))
    });
    if !multi {
        let mut all = Vec::new();
        for &e in elts.iter().skip(1) {
            all.clear();
            t.walk(
                e,
                &mut |_, n| {
                    all.push(n);
                    true
                },
                &mut |_, _| {},
            );
            for &n in &all {
                if t.pos(n).rel() >= RelPos::Newline {
                    t.set_rel(n, RelPos::None);
                }
            }
        }
        return;
    }
    let mut i = 1;
    while i < elts.len() {
        let expr = elts[i];
        let closer = elts.get(i + 1).copied();
        let eb = t.pos(expr).rel() >= RelPos::Newline;
        let cb = closer.is_some_and(|c| t.pos(c).rel() >= RelPos::Newline);
        if eb || cb {
            if !eb {
                t.set_rel(expr, RelPos::Newline);
            }
            if let Some(c) = closer
                && !cb
            {
                t.set_rel(c, RelPos::Newline);
            }
        }
        i += 2;
    }
}

fn break_comprehension_body(t: &mut Tree<'_>, body: NodeId) {
    let Node::Struct { lbrace, elts, .. } = t.node_mut(body) else {
        return;
    };
    if !lbrace.is_valid() {
        *lbrace = Pos::rel_only(RelPos::Blank);
    } else if lbrace.rel() >= RelPos::Newline {
        *lbrace = lbrace.with_rel(RelPos::Blank);
    }
    let elts = elts.clone();
    if annotate_body(t, &elts, true, true, false) {
        raise_rbrace(t, body);
    }
}

fn annotate_body(
    t: &mut Tree<'_>,
    decls: &[NodeId],
    is_struct_body: bool,
    always_open_first: bool,
    is_file: bool,
) -> bool {
    let mut any_inline = false;
    let mut any_comment = false;
    for &d in decls {
        let r = leading_rel_pos(t, d);
        if r == RelPos::Blank || r == RelPos::NoSpace {
            any_inline = true;
        }
        if ends_with_line_comment(t, d) || has_leading_doc_comment(t, d) {
            any_comment = true;
        }
    }
    if any_inline && !any_comment && !is_file {
        return false;
    }
    let open_first = is_struct_body && (always_open_first || decls.len() >= 2);
    let mut fired = false;
    let mut prev: Option<NodeId> = None;
    for &curr in decls {
        let Some(p) = prev else {
            if open_first || (!is_file && has_leading_doc_comment(t, curr)) {
                upgrade_leading(t, curr, RelPos::Newline);
                fired = true;
            }
            prev = Some(curr);
            continue;
        };
        let target = body_target(t, p, curr);
        upgrade_leading(t, curr, target);
        prev = Some(curr);
    }
    fired
}

pub(crate) fn is_def(name: &str) -> bool {
    name.starts_with('#') || name.starts_with("_#")
}

/// Go's `internal.IsDefinition` on a label.
pub(crate) fn is_definition(t: &Tree<'_>, label: Option<NodeId>) -> bool {
    let Some(l) = label else { return false };
    match t.node(l) {
        Node::Alias { expr, .. } => match t.node(*expr) {
            Node::Ident { name, .. } => is_def(t.text(*name)),
            _ => false,
        },
        Node::Ident { name, .. } => is_def(t.text(*name)),
        _ => false,
    }
}

fn body_target(t: &Tree<'_>, prev: NodeId, curr: NodeId) -> RelPos {
    let mut target = RelPos::Newline;
    let prev_import = matches!(t.node(prev), Node::ImportDecl { .. });
    let curr_import = matches!(t.node(curr), Node::ImportDecl { .. });
    if prev_import && curr_import {
        return target;
    }
    if has_comment_at(t, curr, POS_DOC) {
        match t.node(prev) {
            Node::Field(f) => {
                if is_definition(t, f.label) {
                    target = target.max(RelPos::NewSection);
                }
            }
            Node::CommentGroup { .. } => {}
            _ => target = target.max(RelPos::NewSection),
        }
    }
    if matches!(
        t.node(prev),
        Node::Package { .. } | Node::ImportDecl { .. } | Node::CommentGroup { .. }
    ) {
        target = target.max(RelPos::NewSection);
    }
    target
}

fn annotate_import(t: &mut Tree<'_>, d: NodeId) {
    let Node::ImportDecl {
        lparen,
        specs,
        rparen,
        ..
    } = t.node_mut(d)
    else {
        return;
    };
    if !lparen.is_valid() && specs.len() <= 1 {
        return;
    }
    if rparen.rel() < RelPos::Newline {
        *rparen = rparen.with_rel(RelPos::Newline);
    }
    if specs.len() > 1 {
        let specs = specs.clone();
        for s in specs {
            upgrade_leading(t, s, RelPos::Newline);
        }
    }
}

fn upgrade_leading(t: &mut Tree<'_>, n: NodeId, target: RelPos) {
    if target == RelPos::None || leading_rel_pos(t, n) >= target {
        return;
    }
    if let Some(cg) = first_comment_at(t, n, POS_DOC) {
        t.set_rel(cg, target);
    } else if let Some(s) = leading_braceless_struct(t, n) {
        if let Node::Struct { lbrace, .. } = t.node_mut(s) {
            *lbrace = Pos::rel_only(target);
        }
    } else {
        t.set_rel(n, target);
    }
}

fn leading_braceless_struct(t: &Tree<'_>, mut n: NodeId) -> Option<NodeId> {
    loop {
        match t.node(n) {
            Node::Embed { expr } => n = *expr,
            Node::Binary { x, .. } => n = *x,
            Node::Struct { lbrace, .. } => return (!lbrace.is_valid()).then_some(n),
            _ => return None,
        }
    }
}

fn has_leading_doc_comment(t: &Tree<'_>, d: NodeId) -> bool {
    if has_comment_at(t, d, POS_DOC) {
        return true;
    }
    match t.node(d) {
        Node::Embed { expr } => has_comment_at(t, *expr, POS_DOC),
        _ => false,
    }
}

fn merge_doc_comments(t: &mut Tree<'_>, n: NodeId) {
    if matches!(t.node(n), Node::File { .. } | Node::Package { .. }) {
        return;
    }
    let all = t.comments(n);
    let is_doc = |t: &Tree<'_>, cg: NodeId| t.cg_position(cg) == POS_DOC && t.cg_doc(cg);
    if all.iter().filter(|&&cg| is_doc(t, cg)).count() < 2 {
        return;
    }
    let all = all.to_vec();
    let slashes = t.intern("//");
    let mut list: Vec<Comment> = Vec::new();
    for &cg in all.iter().filter(|&&cg| is_doc(t, cg)) {
        if !list.is_empty() {
            list.push(Comment {
                slash: Pos::rel_only(RelPos::Newline),
                text: slashes,
            });
        }
        list.extend_from_slice(t.cg_list(cg));
    }
    let merged = t.push(Node::CommentGroup {
        doc: true,
        line: false,
        position: 0,
        list,
    });
    let mut rebuilt = Vec::with_capacity(all.len());
    let mut inserted = false;
    for cg in all {
        if is_doc(t, cg) {
            if !inserted {
                rebuilt.push(merged);
                inserted = true;
            }
            continue;
        }
        rebuilt.push(cg);
    }
    t.set_comments(n, rebuilt);
}

fn section_separate_doc_comments(t: &mut Tree<'_>, n: NodeId) {
    if !matches!(t.node(n), Node::File { .. } | Node::Package { .. }) {
        return;
    }
    let mut seen = false;
    for cg in t.comments(n).to_vec() {
        if t.cg_position(cg) != POS_DOC || !t.cg_doc(cg) {
            continue;
        }
        if seen && t.pos(cg).rel() < RelPos::NewSection {
            t.set_rel(cg, RelPos::NewSection);
        }
        seen = true;
    }
}

pub(crate) fn ends_with_line_comment(t: &Tree<'_>, mut n: NodeId) -> bool {
    loop {
        if has_trailing_comment(t, n) {
            return true;
        }
        match rightmost_child(t, n) {
            Some(c) => n = c,
            None => return false,
        }
    }
}

fn has_trailing_comment(t: &Tree<'_>, n: NodeId) -> bool {
    t.comments(n).iter().any(|&cg| {
        let p = t.cg_position(cg);
        p >= POS_TRAILING_MIN || (t.cg_line(cg) && p != POS_DOC)
    })
}

fn rightmost_child(t: &Tree<'_>, n: NodeId) -> Option<NodeId> {
    match t.node(n) {
        Node::Field(f) => f.value,
        Node::Embed { expr } | Node::Alias { expr, .. } | Node::Let { expr, .. } => Some(*expr),
        Node::Binary { y, .. } => Some(*y),
        Node::Unary { x, .. } => Some(*x),
        _ => None,
    }
}

/// Go's `pretty.FirstCommentAt`.
pub(crate) fn first_comment_at(t: &Tree<'_>, n: NodeId, pos: i8) -> Option<NodeId> {
    t.comments(n)
        .iter()
        .copied()
        .find(|&cg| t.cg_position(cg) == pos)
}

/// Go's `hasCommentAt`.
pub(crate) fn has_comment_at(t: &Tree<'_>, n: NodeId, pos: i8) -> bool {
    first_comment_at(t, n, pos).is_some()
}

/// Go's `pretty.LeadingRelPos`.
pub(crate) fn leading_rel_pos(t: &Tree<'_>, n: NodeId) -> RelPos {
    match first_comment_at(t, n, POS_DOC) {
        Some(cg) => t.pos(cg).rel(),
        None => t.pos(n).rel(),
    }
}
