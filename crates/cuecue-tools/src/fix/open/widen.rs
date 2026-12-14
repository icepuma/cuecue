//! Widening the closedness of embedded literals (Go's `openNestedClosing` and its helpers).
//!
//! The old semantics inlined an embedded struct literal into the struct embedding it, so the
//! declarations of the enclosing struct also opened the closedness of the values the
//! embedded literal declares. Declaring the extended labels in the nested closed literal
//! reproduces that.

use std::collections::HashSet;

use cuecue_format::{Constraint, FieldData, Node, NodeId, RelPos, Tree};
use cuecue_syntax::lexer::TokenKind as T;

use super::{add_ellipsis, single_embed, todo_comment};
use crate::astutil::{Refs, ident_name, is_def, is_def_or_hidden, label_name, new_ident};
use crate::astutil::{new_call, new_string_label, new_struct};

/// Go's `unparen`.
fn unparen(t: &Tree<'_>, mut x: NodeId) -> NodeId {
    while let Node::Paren { x: inner, .. } = t.node(x) {
        x = *inner;
    }
    x
}

fn elts(t: &Tree<'_>, s: NodeId) -> Vec<NodeId> {
    match t.node(s) {
        Node::Struct { elts, .. } => elts.clone(),
        _ => Vec::new(),
    }
}

/// One literal of an embedding tree in preorder, with the number of entries its subtree
/// spans.
struct EmbeddedLit {
    lit: NodeId,
    span: usize,
}

/// Go's `embeddedLits`.
fn embedded_lits(t: &Tree<'_>, expr: NodeId) -> Vec<EmbeddedLit> {
    if !matches!(t.node(expr), Node::Struct { .. }) {
        return Vec::new();
    }
    let mut lits = vec![EmbeddedLit { lit: expr, span: 0 }];
    for d in elts(t, expr) {
        if let Node::Embed { expr } = t.node(d) {
            lits.extend(embedded_lits(t, *expr));
        }
    }
    lits[0].span = lits.len();
    lits
}

/// Go's `openNestedClosing`.
pub(super) fn open_nested_closing(t: &mut Tree<'_>, refs: &Refs, lit: NodeId) -> bool {
    let mut changed = false;
    let lits = embedded_lits(t, lit);
    let mut flagged = HashSet::new();
    for i in 1..lits.len() {
        let mut decls = Vec::new();
        for (j, l) in lits.iter().enumerate() {
            if j < i || j >= i + lits[i].span {
                decls.extend(elts(t, l.lit));
            }
        }
        if widen_fields(t, refs, lits[i].lit, &decls, false, false) {
            changed = true;
        }
        for &d in &decls {
            if !matches!(t.node(d), Node::Comprehension { .. }) {
                continue;
            }
            let body = comp_body(t, d);
            if widen_fields(t, refs, lits[i].lit, &body, false, false) {
                changed = true;
                if flagged.insert(d) {
                    let cg = todo_comment(
                        t,
                        "the closed paths the comprehension below extends are opened whether or not it fires; the old semantics opened them only when it fired.",
                    );
                    t.add_comment(d, cg);
                }
            }
        }
    }
    changed
}

/// Go's `compBody`.
fn comp_body(t: &Tree<'_>, c: NodeId) -> Vec<NodeId> {
    let Node::Comprehension { value, .. } = t.node(c) else {
        return Vec::new();
    };
    match t.node(*value) {
        Node::Struct { elts, .. } => elts.clone(),
        Node::Comprehension { .. } => comp_body(t, *value),
        _ => Vec::new(),
    }
}

/// Go's `widenClosing`.
fn widen_closing(
    t: &mut Tree<'_>,
    refs: &Refs,
    expr: NodeId,
    decls: &[NodeId],
    closed: bool,
) -> (NodeId, bool) {
    match t.node(expr).clone() {
        Node::Paren { x, .. } => {
            let (nx, changed) = widen_closing(t, refs, x, decls, closed);
            if let Node::Paren { x, .. } = t.node_mut(expr) {
                *x = nx;
            }
            return (expr, changed);
        }
        Node::Binary { x, op, y, .. } => {
            let mut changed = false;
            if op == T::And || op == T::Or {
                let (nx, c1) = widen_closing(t, refs, x, decls, closed);
                let (ny, c2) = widen_closing(t, refs, y, decls, closed);
                if let Node::Binary { x, y, .. } = t.node_mut(expr) {
                    *x = nx;
                    *y = ny;
                }
                changed = c1 || c2;
            }
            return (expr, changed);
        }
        _ => {}
    }
    let Some((s, recursive)) = closing_lit(t, expr, closed) else {
        if let Some(r) = definition_ref(t, refs, expr) {
            let e = add_ellipsis(t, r);
            let embed = t.push(Node::Embed { expr: e });
            let lit = new_struct(t, vec![embed]);
            if !widen_fields(t, refs, lit, decls, true, true) {
                return (expr, false);
            }
            t.set_rel(lit, RelPos::NoSpace);
            let fun = new_ident(t, "__closeAll");
            return (new_call(t, fun, vec![lit]), true);
        }
        let u = unparen(t, expr);
        if matches!(t.node(u), Node::Struct { .. }) {
            return (expr, widen_fields(t, refs, u, decls, false, false));
        }
        return (expr, false);
    };
    if elts(t, s)
        .iter()
        .any(|&d| matches!(t.node(d), Node::Ellipsis { .. }))
    {
        return (expr, false);
    }
    (expr, widen_fields(t, refs, s, decls, recursive, true))
}

/// Go's `definitionRef`.
pub(super) fn definition_ref(t: &Tree<'_>, refs: &Refs, expr: NodeId) -> Option<NodeId> {
    let x = unparen(t, expr);
    match t.node(x) {
        Node::Struct { .. } => sole_embed_expr(t, refs, x).and_then(|e| definition_ref(t, refs, e)),
        Node::Ident { .. } => ident_name(t, x).is_some_and(is_def).then_some(x),
        Node::Selector { x: inner, sel } => {
            if ident_name(t, *sel).is_some_and(is_def) || definition_ref(t, refs, *inner).is_some()
            {
                Some(x)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Go's `widenValue`.
fn widen_value(t: &mut Tree<'_>, refs: &Refs, expr: Option<NodeId>) -> NodeId {
    let Some(decls) = expr.and_then(|e| own_decls(t, e)) else {
        return new_ident(t, "_");
    };
    let lit = new_struct(t, Vec::new());
    widen_fields(t, refs, lit, &decls, true, true);
    t.set_rel(lit, RelPos::NoSpace);
    lit
}

/// Go's `widenFields`.
fn widen_fields(
    t: &mut Tree<'_>,
    refs: &Refs,
    s: NodeId,
    decls: &[NodeId],
    recursive: bool,
    inject: bool,
) -> bool {
    let mut changed = false;
    for &d in decls {
        let Node::Field(f) = t.node(d).clone() else {
            continue;
        };
        let Some(name) = f.label.and_then(|l| widen_label(t, l)) else {
            continue;
        };
        let mut declared = false;
        for e in elts(t, s) {
            let Node::Field(g) = t.node(e).clone() else {
                continue;
            };
            if g.label.and_then(|l| widen_label(t, l)).as_deref() != Some(name.as_str()) {
                continue;
            }
            declared = true;
            let own = f.value.and_then(|v| own_decls(t, v)).unwrap_or_default();
            let Some(gv) = g.value else { continue };
            let (v, c) = widen_closing(t, refs, gv, &own, recursive);
            if c {
                if let Node::Field(g) = t.node_mut(e) {
                    g.value = Some(v);
                }
                changed = true;
            }
        }
        if !declared && inject {
            let label = new_string_label(t, &name);
            let value = widen_value(t, refs, f.value);
            let field = t.push(Node::Field(FieldData {
                label: Some(label),
                constraint: Constraint::Optional,
                value: Some(value),
                ..FieldData::default()
            }));
            if let Node::Struct { elts, .. } = t.node_mut(s) {
                elts.push(field);
            }
            changed = true;
        }
    }
    changed
}

/// Go's `ownDecls`.
fn own_decls(t: &Tree<'_>, expr: NodeId) -> Option<Vec<NodeId>> {
    let x = unparen(t, expr);
    match t.node(x) {
        Node::Struct { elts, .. } => Some(elts.clone()),
        Node::Binary { x, op, y, .. } if *op == T::And => {
            let a = own_decls(t, *x);
            let b = own_decls(t, *y);
            if a.is_none() && b.is_none() {
                return None;
            }
            let mut v = a.unwrap_or_default();
            v.extend(b.unwrap_or_default());
            Some(v)
        }
        _ => None,
    }
}

/// Go's `closingLit`.
fn closing_lit(t: &Tree<'_>, expr: NodeId, closed: bool) -> Option<(NodeId, bool)> {
    match t.node(expr) {
        Node::Struct { .. } => closed.then_some((expr, true)),
        Node::Call { fun, args, .. } => {
            if args.len() != 1 {
                return None;
            }
            let arg = args[0];
            match ident_name(t, *fun)? {
                "close" | "__reclose" => {
                    if matches!(t.node(arg), Node::Struct { .. }) {
                        return Some((arg, false));
                    }
                    closing_lit(t, arg, closed)
                }
                "__closeAll" => matches!(t.node(arg), Node::Struct { .. }).then_some((arg, true)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Go's `widenLabel`.
fn widen_label(t: &Tree<'_>, l: NodeId) -> Option<String> {
    let (name, _) = label_name(t, l).ok()?;
    (!is_def_or_hidden(&name)).then_some(name)
}

/// Go's `soleEmbedExpr`.
fn sole_embed_expr(t: &Tree<'_>, refs: &Refs, s: NodeId) -> Option<NodeId> {
    let e = single_embed(t, refs, s)?;
    if !t.comments(s).is_empty() || !t.comments(e).is_empty() {
        return None;
    }
    match t.node(e) {
        Node::Embed { expr } => Some(*expr),
        _ => None,
    }
}
