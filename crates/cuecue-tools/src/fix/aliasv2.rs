//! The `aliasv2` rewrite: old-style aliases (`X=label`, `[X=expr]`, `label: X=value`) become
//! postfix aliases and `let` clauses (Go's `fixAliasV2`).

use std::collections::HashMap;

use cuecue_format::{FieldData, Node, NodeId, Pos, RelPos};

use crate::SourceFile;
use crate::astutil::{self, Cursor, ident_name, new_ident, new_predeclared, new_struct};

/// Go's `fixAliasV2`: rewrites until no old-style alias is left, as nested aliases surface
/// one pass at a time.
pub(super) fn fix_alias_v2(f: &mut SourceFile<'_>) -> bool {
    let mut has_changes = false;
    while pass(f) {
        has_changes = true;
    }
    has_changes
}

/// Whether `n` can be a label (Go's `ast.Label`).
fn is_label(n: &Node) -> bool {
    matches!(
        n,
        Node::Alias { .. }
            | Node::Ident { .. }
            | Node::BasicLit { .. }
            | Node::Interpolation { .. }
            | Node::List { .. }
            | Node::Paren { .. }
    )
}

fn new_postfix_alias(c: &mut Cursor<'_, '_>, field: NodeId) -> NodeId {
    c.tree.push(Node::PostfixAlias {
        tilde: Pos::NONE,
        label: None,
        field,
    })
}

/// Go's `fixAliasV2Pass`.
fn pass(f: &mut SourceFile<'_>) -> bool {
    let mut has_changes = false;
    // The nodes references resolved against, mapped to their replacements.
    let mut relink: HashMap<NodeId, NodeId> = HashMap::new();
    let root = f.root;
    f.root = astutil::apply(
        &mut f.tree,
        &mut f.refs,
        root,
        Some(&mut |c: &mut Cursor<'_, '_>| {
            let n = c.node();
            let Node::Field(fd) = c.tree.node(n).clone() else {
                return true;
            };
            let FieldData { label, value, .. } = fd;
            if let Some(alias) = label
                && let Node::Alias { ident, expr } = *c.tree.node(alias)
                && is_label(c.tree.node(expr))
            {
                has_changes = true;
                let rel = c.tree.pos(alias).rel();
                if ident_name(c.tree, ident) != Some("_") {
                    let pa = new_postfix_alias(c, ident);
                    c.tree.set_rel(ident, RelPos::NoSpace);
                    if let Node::Field(fd) = c.tree.node_mut(n) {
                        fd.alias = Some(pa);
                    }
                }
                if let Node::Field(fd) = c.tree.node_mut(n) {
                    fd.label = Some(expr);
                }
                c.tree.set_rel(expr, rel);
            }
            let label = match c.tree.node(n) {
                Node::Field(fd) => fd.label,
                _ => None,
            };
            if let Some(list) = label
                && let Node::List { elts, .. } = c.tree.node(list)
                && elts.len() == 1
                && let Node::Alias { ident, expr } = *c.tree.node(elts[0])
            {
                has_changes = true;
                if ident_name(c.tree, ident) != Some("_") {
                    let alias = match c.tree.node(n) {
                        Node::Field(fd) => fd.alias,
                        _ => None,
                    };
                    let pa = if let Some(a) = alias {
                        a
                    } else {
                        let blank = new_ident(c.tree, "_");
                        let pa = new_postfix_alias(c, blank);
                        if let Node::Field(fd) = c.tree.node_mut(n) {
                            fd.alias = Some(pa);
                        }
                        pa
                    };
                    if let Node::PostfixAlias { label, .. } = c.tree.node_mut(pa) {
                        *label = Some(ident);
                    }
                    c.tree.set_rel(ident, RelPos::NoSpace);
                }
                if let Node::List { elts, .. } = c.tree.node_mut(list) {
                    elts[0] = expr;
                }
                c.tree.set_rel(expr, RelPos::None);
            }
            if let Some(v) = value
                && let Node::Alias { ident, expr } = *c.tree.node(v)
            {
                has_changes = true;
                if ident_name(c.tree, ident) == Some("_") {
                    if let Node::Field(fd) = c.tree.node_mut(n) {
                        fd.value = Some(expr);
                    }
                    return true;
                }
                let (s, let_, wrapped) = bind_self_alias(c, ident, expr);
                if wrapped {
                    relink.insert(expr, s);
                }
                if let Node::Field(fd) = c.tree.node_mut(n) {
                    fd.value = Some(s);
                }
                relink.insert(v, let_);
            }
            true
        }),
        None,
    );
    if !relink.is_empty() {
        f.refs.remap(&relink);
    }
    has_changes
}

/// Go's `internal.BindSelfAlias`: `X=value` becomes `{let X = self, value}` (a struct
/// literal value takes the let itself). Returns the struct, the let clause and whether the
/// value was wrapped.
fn bind_self_alias(c: &mut Cursor<'_, '_>, ident: NodeId, value: NodeId) -> (NodeId, NodeId, bool) {
    let (s, wrapped) = if matches!(c.tree.node(value), Node::Struct { .. }) {
        (value, false)
    } else {
        let e = c.tree.push(Node::Embed { expr: value });
        (new_struct(c.tree, vec![e]), true)
    };
    let expr = new_predeclared(c.tree, c.refs, "self");
    let let_ = c.tree.push(Node::Let {
        pos: Pos::NONE,
        ident,
        expr,
    });
    if let Node::Struct { elts, .. } = c.tree.node_mut(s) {
        elts.insert(0, let_);
    }
    (s, let_, wrapped)
}
