//! The `openlists` rewrite (Go's `fixOpenLists`): makes a file keep its meaning under the
//! openlists experiment.
//!
//! Without the experiment a list literal without a trailing ellipsis is closed, and so is a
//! list produced by slicing or by a builtin; with it, such lists are open outside
//! definitions. A list literal is closed by writing it `#[...]`; a slice or a call to a
//! builtin returning a list is wrapped in `close`. With the experiment `#[` starts a closed
//! list, so an index or slice of a definition named `#` is written `(#)[...]`.

use std::collections::HashMap;
use std::sync::OnceLock;

use cuecue_eval::Kind;
use cuecue_eval::builtin::Registry;
use cuecue_format::{Node, NodeId, Pos, RelPos};
use cuecue_syntax::lexer::TokenKind as T;

use super::wrap_call;
use crate::SourceFile;
use crate::astutil::{self, Cursor, ident_name, import_specs, label_name};

/// The builtin packages, whose declared result kinds tell which builtins return a list.
fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(|| {
        let mut r = Registry::with_core();
        cuecue_pkg::register_all(&mut r);
        r
    })
}

/// Go's `fixOpenLists`.
pub(super) fn fix_open_lists(f: &mut SourceFile<'_>) -> bool {
    let imports = import_paths(f);
    rewrite_open_lists(f, &|c, call| returns_list(c, call, &imports))
}

/// Go's `importPaths`: the import paths of a file by the name it refers to them with.
fn import_paths(f: &SourceFile<'_>) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for spec in import_specs(&f.tree, f.root) {
        let Node::ImportSpec { name, path } = f.tree.node(spec) else {
            continue;
        };
        let Ok((p, _)) = label_name(&f.tree, *path) else {
            continue;
        };
        let n = match name {
            Some(n) => ident_name(&f.tree, *n).unwrap_or_default().to_owned(),
            None => p.rsplit('/').next().unwrap_or_default().to_owned(),
        };
        m.insert(n, p);
    }
    m
}

/// Go's `returnsList`: whether `call` calls a builtin whose declared result is a list.
fn returns_list(c: &Cursor<'_, '_>, call: NodeId, imports: &HashMap<String, String>) -> bool {
    let Node::Call { fun, .. } = c.tree.node(call) else {
        return false;
    };
    let Node::Selector { x, sel } = c.tree.node(*fun) else {
        return false;
    };
    let Some(x) = ident_name(c.tree, *x) else {
        return false;
    };
    let Some(path) = imports.get(x).filter(|p| !p.is_empty()) else {
        return false;
    };
    let Ok((name, _)) = label_name(c.tree, *sel) else {
        return false;
    };
    let r = registry();
    r.lookup(path, &name)
        .and_then(|id| r.func(id))
        .is_some_and(|f| f.result == Kind::LIST)
}

type ReturnsList<'r> = &'r dyn Fn(&Cursor<'_, '_>, NodeId) -> bool;

/// Go's `rewriteOpenLists`.
fn rewrite_open_lists(f: &mut SourceFile<'_>, returns_list: ReturnsList<'_>) -> bool {
    let mut changed = false;
    let root = f.root;
    f.root = astutil::apply(
        &mut f.tree,
        &mut f.refs,
        root,
        None,
        Some(&mut |c: &mut Cursor<'_, '_>| {
            let n = c.node();
            match c.tree.node(n).clone() {
                Node::List { hash, elts, .. } => {
                    let open = elts
                        .last()
                        .is_some_and(|&e| matches!(c.tree.node(e), Node::Ellipsis { .. }));
                    if !is_close_arg(c) && !hash.is_valid() && !open && !is_label(c) {
                        if let Node::List { hash, lbrack, .. } = c.tree.node_mut(n) {
                            *hash = *lbrack;
                            *lbrack = lbrack.with_rel(RelPos::NoSpace);
                        }
                        changed = true;
                    }
                }
                Node::Index { x, .. } => {
                    if parenthesize_hash(c, n, x) {
                        changed = true;
                    }
                }
                Node::Slice { x, .. } => {
                    if parenthesize_hash(c, n, x) {
                        changed = true;
                    }
                    let x = match c.tree.node(n) {
                        Node::Slice { x, .. } => *x,
                        _ => x,
                    };
                    if !is_close_arg(c) && !is_string_lit(c, x) {
                        let w = wrap_call(c.tree, "close", n);
                        c.replace(w);
                        changed = true;
                    }
                }
                Node::Call { .. } if !is_close_arg(c) && returns_list(c, n) => {
                    let w = wrap_call(c.tree, "close", n);
                    c.replace(w);
                    changed = true;
                }
                _ => {}
            }
            true
        }),
    );
    changed
}

/// Go's `parenthesizeHash`: writes an indexed definition named `#` as `(#)`.
fn parenthesize_hash(c: &mut Cursor<'_, '_>, n: NodeId, x: NodeId) -> bool {
    if ident_name(c.tree, x) != Some("#") {
        return false;
    }
    let p = c.tree.push(Node::Paren {
        lparen: Pos::NONE,
        x,
        rparen: Pos::NONE,
    });
    c.tree.replace_child(n, x, p);
    true
}

/// Go's `isLabel`: whether the node is the label of a field, possibly behind an alias.
fn is_label(c: &Cursor<'_, '_>) -> bool {
    let mut n = c.node();
    let mut up = 1;
    let Some(mut p) = c.ancestor(up) else {
        return false;
    };
    if let Node::Alias { expr, .. } = c.tree.node(p)
        && *expr == n
    {
        n = p;
        up += 1;
        let Some(q) = c.ancestor(up) else {
            return false;
        };
        p = q;
    }
    matches!(c.tree.node(p), Node::Field(f) if f.label == Some(n))
}

/// Go's `isStringLit`: a string or bytes literal, whose slice is not a list.
fn is_string_lit(c: &Cursor<'_, '_>, x: NodeId) -> bool {
    match c.tree.node(x) {
        Node::BasicLit { kind, .. } => *kind == T::String,
        Node::Interpolation { .. } => true,
        _ => false,
    }
}

/// Go's `isCloseArg`: whether the node is the only argument of a call to `close`.
fn is_close_arg(c: &Cursor<'_, '_>) -> bool {
    let Some(p) = c.ancestor(1) else {
        return false;
    };
    let Node::Call { fun, args, .. } = c.tree.node(p) else {
        return false;
    };
    args.len() == 1 && args[0] == c.node() && ident_name(c.tree, *fun) == Some("close")
}
