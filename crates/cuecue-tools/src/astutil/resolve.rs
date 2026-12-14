//! Go's `astutil.Resolve`: binds each identifier to the declaration it refers to. The scope
//! walk is the parser's ([`cuecue_syntax::scope`]), run here over a rewritable tree; it is
//! shared with [`super::sanitize`], as in Go, through [`Hooks`].

use cuecue_format::{Node, NodeId, Tree};
use cuecue_syntax::scope::{self, Kind, ScopeTree, View};

use super::{PREDECLARED, Refs, ident_name, label_name, parse_import_spec};

pub(crate) use cuecue_syntax::scope::ScopeId;

/// A rewritable tree and the resolution of its identifiers, as the scope walk reads them.
#[derive(Debug)]
pub(crate) struct Ctx<'t, 'a> {
    pub(crate) tree: &'t mut Tree<'a>,
    pub(crate) refs: &'t mut Refs,
}

pub(crate) type Walker<'w, 't, 'a> = scope::Walker<'w, Ctx<'t, 'a>>;
pub(crate) type Entry = scope::Entry<NodeId>;

/// The node `n` unless it is the predeclared sentinel.
pub(crate) fn real<'t>(t: &'t Tree<'_>, n: NodeId) -> Option<&'t Node> {
    (n != PREDECLARED && (n.0 as usize) < t.len()).then(|| t.node(n))
}

pub(crate) fn is_import_spec(t: &Tree<'_>, n: Option<NodeId>) -> bool {
    n.and_then(|n| real(t, n))
        .is_some_and(|n| matches!(n, Node::ImportSpec { .. }))
}

impl ScopeTree for Ctx<'_, '_> {
    type Id = NodeId;

    fn kind(&self, n: NodeId) -> Kind {
        match real(self.tree, n) {
            Some(Node::Field(_)) => Kind::Field,
            Some(Node::Let { .. }) => Kind::Let,
            Some(Node::Try { .. }) => Kind::Try,
            Some(Node::Alias { .. }) => Kind::Alias,
            Some(Node::PostfixAlias { .. }) => Kind::PostfixAlias,
            Some(Node::For { .. }) => Kind::For,
            Some(Node::ImportSpec { .. }) => Kind::ImportSpec,
            Some(Node::FuncParam(_)) => Kind::FuncParam,
            Some(Node::List { .. }) => Kind::List,
            _ => Kind::Other,
        }
    }

    fn view(&self, n: NodeId) -> View<NodeId> {
        let Some(node) = real(self.tree, n) else {
            return View::Other;
        };
        match node.clone() {
            Node::File { decls: elts } | Node::Struct { elts, .. } => View::Scope(elts),
            Node::Field(f) => View::Field {
                label: f.label,
                alias: f.alias,
                value: f.value,
            },
            Node::Alias { ident, expr } => View::Alias { ident, expr },
            Node::PostfixAlias { label, field, .. } => View::PostfixAlias { label, field },
            Node::Let { ident, expr, .. } => View::Let { ident, expr },
            Node::Try { ident, expr, .. } => View::Try { ident, expr },
            Node::For {
                key, value, source, ..
            } => View::For { key, value, source },
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => View::Comprehension {
                clauses,
                value,
                fallback: fallback.and_then(|f| match *self.tree.node(f) {
                    Node::Fallback { body, .. } => Some(body),
                    _ => None,
                }),
            },
            Node::Func {
                params, ret, body, ..
            } => View::Func { params, ret, body },
            Node::FuncParam(f) => View::FuncParam {
                label: f.label,
                alias: f.alias,
                value: f.value,
                default: f.default,
            },
            Node::ImportDecl { specs, .. } => View::ImportDecl(specs),
            Node::ImportSpec { .. } => View::ImportSpec,
            Node::List { elts, .. } => View::List(elts),
            Node::Paren { .. } => View::Paren,
            Node::Interpolation { .. } => View::Interpolation,
            Node::Selector { x, .. } => View::Selector(x),
            Node::Ident { .. } => View::Ident,
            _ => View::Other,
        }
    }

    fn children(&self, n: NodeId, out: &mut Vec<NodeId>) {
        self.tree.children(n, out);
    }

    fn ident_name(&self, n: NodeId) -> Option<String> {
        real(self.tree, n)?;
        ident_name(self.tree, n).map(str::to_owned)
    }

    fn label_ident(&self, n: NodeId) -> Option<String> {
        match label_name(self.tree, n) {
            Ok((name, true)) => Some(name),
            _ => None,
        }
    }

    fn import_ident(&self, spec: NodeId) -> String {
        parse_import_spec(self.tree, spec).unwrap_or_default().ident
    }

    fn is_real(&self, n: NodeId) -> bool {
        real(self.tree, n).is_some()
    }
}

/// Go's `resolveIdent`.
struct ResolveHooks {
    unresolved: Vec<NodeId>,
}

impl scope::Hooks<Ctx<'_, '_>> for ResolveHooks {
    fn ident(&mut self, w: &mut Walker<'_, '_, '_>, s: ScopeId, x: NodeId) -> bool {
        let Some(name) = w.t.label_ident(x) else {
            return false;
        };
        let (_, obj, e) = w.lookup(s, &name);
        let Some(node) = e.node else {
            self.unresolved.push(x);
            return true;
        };
        match w.t.refs.node(x) {
            None => {
                w.t.refs.set_node(x, Some(node));
                w.t.refs.set_scope(x, obj);
            }
            Some(n) if n == node => w.t.refs.set_scope(x, obj),
            Some(n) => {
                let r = w.resolve_scope(Some(s), &name, n);
                if r.is_none() {
                    self.unresolved.push(x);
                }
                w.t.refs.set_scope(x, r.and_then(|r| r.0));
            }
        }
        true
    }
}

/// Go's `astutil.Resolve`: resolves the identifiers of the tree rooted at `root` into
/// `refs`, and returns those that do not resolve.
pub fn resolve(t: &mut Tree<'_>, root: NodeId, refs: &mut Refs) -> Vec<NodeId> {
    let mut c = Ctx { tree: t, refs };
    let mut w = Walker::new(&mut c);
    let s = w.root();
    let mut h = ResolveHooks {
        unresolved: Vec::new(),
    };
    w.walk(&mut h, root, s);
    h.unresolved
}
