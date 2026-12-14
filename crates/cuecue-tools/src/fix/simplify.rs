//! `cue fix --simplify` (Go's `fix.simplify`): drops `_` from conjunctions and disjunctions
//! and needless parentheses.

use cuecue_format::{Node, NodeId, RelPos, Tree};
use cuecue_syntax::lexer::TokenKind as T;

use crate::SourceFile;
use crate::astutil::{self, Cursor, ident_name};

pub(super) fn simplify(f: &mut SourceFile<'_>) {
    let root = f.root;
    f.root = astutil::apply(
        &mut f.tree,
        &mut f.refs,
        root,
        None,
        Some(&mut |c: &mut Cursor<'_, '_>| {
            let x = c.node();
            let y = elide_top(c.tree, x);
            if y != x {
                c.replace(y);
            }
            true
        }),
    );
}

/// Go's `isTop`.
pub(super) fn is_top(t: &Tree<'_>, x: NodeId) -> bool {
    ident_name(t, x) == Some("_")
}

fn elide_top(t: &mut Tree<'_>, x: NodeId) -> NodeId {
    match *t.node(x) {
        Node::Binary { x: a, op, y: b, .. } => match op {
            T::Or => {
                if is_top(t, a) {
                    return a;
                }
                if is_top(t, b) {
                    t.set_rel(b, RelPos::None);
                    return b;
                }
            }
            T::And => {
                if is_top(t, a) {
                    t.set_rel(b, RelPos::None);
                    return b;
                }
                if is_top(t, b) {
                    return a;
                }
            }
            _ => {}
        },
        Node::Paren { x: inner, .. } => match t.node(inner) {
            Node::Binary { .. } | Node::Unary { .. } => {}
            Node::Ident { .. } => {
                // (#)[i] indexes a definition named #; without the parentheses #[ starts a
                // closed list under the openlists experiment.
                if ident_name(t, inner) != Some("#") {
                    return inner;
                }
            }
            _ => return inner,
        },
        _ => {}
    }
    x
}
