//! The `--simplify` rewrites of Go's `cue/format` (`style_inline.go`, `style_ellipsis.go`,
//! `style_labels.go`).

use crate::style::POS_DOC;
use crate::tree::{Node, NodeId, Pos, RelPos, Tree};

/// Go's `inlineStructValue`: `a: { b: c }` becomes `a: b: c`.
pub(crate) fn inline_struct_value(t: &mut Tree<'_>, mut f: NodeId) {
    while let Some(sl) = can_inline_field_value(t, f) {
        if let Node::Struct {
            lbrace,
            rbrace,
            elts,
            ..
        } = t.node_mut(sl)
        {
            *lbrace = Pos::NONE;
            *rbrace = Pos::NONE;
            let inner = elts[0];
            let label = match t.node(inner) {
                Node::Field(fd) => fd.label,
                _ => None,
            };
            if let Some(l) = label
                && t.pos(l).rel() >= RelPos::Newline
            {
                t.set_rel(l, RelPos::None);
            }
            f = inner;
        }
    }
}

fn can_inline_field_value(t: &Tree<'_>, f: NodeId) -> Option<NodeId> {
    let Node::Field(fd) = t.node(f) else {
        return None;
    };
    if !fd.attrs.is_empty() {
        return None;
    }
    let sl = fd.value?;
    let Node::Struct { elts, .. } = t.node(sl) else {
        return None;
    };
    if elts.len() != 1 || !t.comments(sl).is_empty() {
        return None;
    }
    let Node::Field(inner) = t.node(elts[0]) else {
        return None;
    };
    if !inner.attrs.is_empty() || !t.comments(elts[0]).is_empty() {
        return None;
    }
    // ponytail: Go's ast.DocComments also counts inherited doc comments of field chains.
    if t.comments(f).iter().any(|&cg| t.cg_position(cg) == POS_DOC) {
        return None;
    }
    Some(sl)
}

/// Go's `mergeEllipsisDecls`: `[_]: _` and `[string]: _` become a trailing `...`.
pub(crate) fn merge_ellipsis_decls(t: &mut Tree<'_>, n: NodeId) {
    let decls = match t.node(n) {
        Node::File { decls } => decls.clone(),
        Node::Struct { elts, .. } => elts.clone(),
        _ => return,
    };
    let mut string_bound = None;
    let mut kept = Vec::with_capacity(decls.len());
    let mut merged = Vec::new();
    let mut removed = false;
    for d in decls {
        if is_ellipsis_decl(t, d, n, &mut string_bound) {
            removed = true;
            merged.extend_from_slice(t.comments(d));
        } else {
            kept.push(d);
        }
    }
    if !removed {
        return;
    }
    let e = t.push(Node::Ellipsis {
        pos: Pos::NONE,
        ty: None,
    });
    t.set_comments(e, merged);
    kept.push(e);
    match t.node_mut(n) {
        Node::File { decls } => *decls = kept,
        Node::Struct { elts, .. } => *elts = kept,
        _ => {}
    }
}

fn is_ellipsis_decl(
    t: &Tree<'_>,
    d: NodeId,
    root: NodeId,
    string_bound: &mut Option<bool>,
) -> bool {
    let name = |n: NodeId| match t.node(n) {
        Node::Ident { name, .. } => Some(t.text(*name)),
        _ => None,
    };
    match t.node(d) {
        Node::Ellipsis { ty, .. } => ty.is_none(),
        Node::Field(f) => {
            let (Some(v), Some(l)) = (f.value, f.label) else {
                return false;
            };
            if name(v) != Some("_") {
                return false;
            }
            let Node::List { elts, .. } = t.node(l) else {
                return false;
            };
            if elts.len() != 1 {
                return false;
            }
            let i = elts[0];
            let Some(iname) = name(i) else { return false };
            if !f.attrs.is_empty()
                || !t.comments(l).is_empty()
                || !t.comments(i).is_empty()
                || !t.comments(v).is_empty()
            {
                return false;
            }
            match iname {
                "_" => true,
                "string" => !*string_bound.get_or_insert_with(|| binds_name(t, root, "string")),
                _ => false,
            }
        }
        _ => false,
    }
}

fn binds_name(t: &Tree<'_>, root: NodeId, want: &str) -> bool {
    let is = |n: Option<NodeId>| {
        n.is_some_and(|n| matches!(t.node(n), Node::Ident { name, .. } if t.text(*name) == want))
    };
    let label_binds = |l: Option<NodeId>| match l.map(|l| t.node(l)) {
        Some(Node::Alias { expr, .. }) => is(Some(*expr)),
        _ => is(l),
    };
    let mut found = false;
    t.walk(
        root,
        &mut |t, n| {
            if found {
                return false;
            }
            found = match t.node(n) {
                Node::Field(f) | Node::FuncParam(f) => label_binds(f.label),
                Node::PostfixAlias { label, field, .. } => is(*label) || is(Some(*field)),
                Node::Alias { ident, .. } | Node::Let { ident, .. } => is(Some(*ident)),
                Node::Try { ident, .. } => is(*ident),
                Node::For { key, value, .. } => is(*key) || is(Some(*value)),
                Node::ImportSpec { name, path } => match name {
                    Some(_) => is(*name),
                    None => match t.node(*path) {
                        Node::BasicLit { value, .. } => import_ident(t.text(*value)) == want,
                        _ => false,
                    },
                },
                _ => false,
            };
            !found
        },
        &mut |_, _| {},
    );
    found
}

/// The default identifier of an import path: its last element, minus any `@v` or `:pkg`.
fn import_ident(lit: &str) -> &str {
    let p = lit.trim_matches('"');
    if let Some((_, pkg)) = p.rsplit_once(':') {
        return pkg;
    }
    let p = p.split('@').next().unwrap_or(p);
    p.rsplit('/').next().unwrap_or(p)
}

/// Go's `simplifyLabels`.
// ponytail: not ported yet; `--simplify` leaves quoted labels as written.
pub(crate) fn labels(_t: &mut Tree<'_>, _root: NodeId) {}
