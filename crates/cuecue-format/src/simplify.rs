//! The `--simplify` rewrites of Go's `cue/format` (`style_inline.go`, `style_ellipsis.go`,
//! `style_labels.go`).

use crate::style::POS_DOC;
use crate::tree::{Node, NodeId, Pos, RelPos, Tree};

/// Go's `inlineStructValue`: `a: { b: c }` becomes `a: b: c`.
pub(crate) fn inline_struct_value(t: &mut Tree<'_>, mut f: NodeId, docs: &DocInfo) {
    while let Some(sl) = can_inline_field_value(t, f, docs) {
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

fn can_inline_field_value(t: &Tree<'_>, f: NodeId, docs: &DocInfo) -> Option<NodeId> {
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
    if docs.has_doc_comments(t, f) {
        return None;
    }
    Some(sl)
}

/// What Go's `ast.ResolveComments` records at parse time: for each field, whether it ends a
/// field chain and the doc comments it inherits from the chain above it.
#[derive(Debug, Default)]
pub(crate) struct DocInfo {
    leaf: std::collections::HashSet<NodeId>,
    inherited: std::collections::HashMap<NodeId, Vec<NodeId>>,
}

impl DocInfo {
    /// Go's `ast.DocComments(f)` of a field: the doc comments inherited from its chain,
    /// then, for a chain leaf, its own.
    pub(crate) fn doc_comments(&self, t: &Tree<'_>, f: NodeId) -> Vec<NodeId> {
        let mut docs = self.inherited.get(&f).cloned().unwrap_or_default();
        if self.leaf.contains(&f) {
            docs.extend(
                t.comments(f)
                    .iter()
                    .copied()
                    .filter(|&cg| t.cg_doc(cg) && t.cg_position(cg) == POS_DOC),
            );
        }
        docs
    }

    /// Go's `len(ast.DocComments(f)) > 0`.
    fn has_doc_comments(&self, t: &Tree<'_>, f: NodeId) -> bool {
        !self.doc_comments(t, f).is_empty()
    }
}

pub(crate) fn resolve_comments(t: &Tree<'_>, root: NodeId) -> DocInfo {
    let mut info = DocInfo::default();
    let mut inherited: Vec<NodeId> = Vec::new();
    t.walk(
        root,
        &mut |t, n| {
            if !matches!(t.node(n), Node::Field(_)) {
                return true;
            }
            if is_field_chain_leaf(t, n) {
                info.leaf.insert(n);
                if !inherited.is_empty() {
                    info.inherited.insert(n, std::mem::take(&mut inherited));
                }
            } else {
                inherited.extend(
                    t.comments(n)
                        .iter()
                        .copied()
                        .filter(|&cg| t.cg_doc(cg) && t.cg_position(cg) == POS_DOC),
                );
            }
            true
        },
        &mut |_, _| {},
    );
    info
}

/// Go's `ast.DocComments` for every field under `root` (after `ast.ResolveComments`): the
/// comment groups documenting it, by field.
pub fn doc_comments(t: &Tree<'_>, root: NodeId) -> std::collections::HashMap<NodeId, Vec<NodeId>> {
    let info = resolve_comments(t, root);
    let mut out = std::collections::HashMap::new();
    t.walk(
        root,
        &mut |t, n| {
            if matches!(t.node(n), Node::Field(_)) {
                out.insert(n, info.doc_comments(t, n));
            }
            true
        },
        &mut |_, _| {},
    );
    out
}

fn is_field_chain_leaf(t: &Tree<'_>, f: NodeId) -> bool {
    let Node::Field(fd) = t.node(f) else {
        return true;
    };
    let Some(v) = fd.value else { return true };
    let Node::Struct {
        elts,
        lbrace,
        rbrace,
        ..
    } = t.node(v)
    else {
        return true;
    };
    if elts.len() != 1 || lbrace.is_valid() || rbrace.is_valid() {
        return true;
    }
    let Node::Field(child) = t.node(elts[0]) else {
        return true;
    };
    // Go's `ast.LabelName` fails for patterns and dynamic labels.
    match child.label.map(|l| t.node(l)) {
        Some(Node::Alias { expr, .. }) => {
            !matches!(t.node(*expr), Node::Ident { .. } | Node::BasicLit { .. })
        }
        Some(Node::Ident { .. }) => false,
        Some(Node::BasicLit { kind, value, .. }) => {
            *kind == cuecue_syntax::lexer::TokenKind::String
                && cuecue_syntax::literal::unquote(t.text(*value)).is_err()
        }
        _ => true,
    }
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

/// Go's `simplifyLabels`: unquotes string labels nothing can reference by name, and turns
/// `["x"]: v` patterns into `"x"?: v`.
pub(crate) fn labels(t: &mut Tree<'_>, root: NodeId) {
    let mut ls = Labels {
        scopes: vec![Scope::default()],
        patterns: Vec::new(),
        renames: Vec::new(),
    };
    ls.mark(t, root, 0, Mark::References);
    for (field, lit) in ls.patterns {
        let lbrack = match t.node(field) {
            Node::Field(f) => f.label.map_or(Pos::NONE, |l| t.pos(l)),
            _ => Pos::NONE,
        };
        if let Node::BasicLit { pos, .. } = t.node_mut(lit) {
            *pos = lbrack;
        }
        if let Node::Field(f) = t.node_mut(field) {
            f.label = Some(lit);
            f.constraint = crate::tree::Constraint::Optional;
        }
    }
    for (field, lit, name) in ls.renames {
        let pos = t.pos(lit);
        let name = t.intern(&name);
        let id = t.push(Node::Ident { pos, name });
        if let Node::Field(f) = t.node_mut(field) {
            f.label = Some(id);
        }
    }
}

#[derive(Default)]
struct Scope {
    parent: Option<usize>,
    /// Unquotable string labels; `false` once something references the name.
    names: std::collections::HashMap<String, bool>,
    bound: std::collections::HashSet<String>,
}

struct Labels {
    scopes: Vec<Scope>,
    /// Deferred `simplifyPatternLabel` rewrites: (field, string literal).
    patterns: Vec<(NodeId, NodeId)>,
    /// Deferred label unquotings: (field, string literal, name).
    renames: Vec<(NodeId, NodeId, String)>,
}

#[derive(Clone, Copy)]
enum Mark {
    References,
    LabelReferences,
    Strings,
}

/// Go's `strconv.Unquote` for the double-quoted labels the simplifier considers.
fn unquote_simple(v: &str) -> Option<String> {
    if !v.starts_with('"') || v.starts_with("\"\"\"") || v.contains("\\(") {
        return None;
    }
    cuecue_syntax::literal::unquote(v).ok()?.into_string().ok()
}

fn needs_quoting(s: &str) -> bool {
    s.starts_with('#') || s.starts_with('_') || !crate::convert::is_valid_ident(s)
}

impl Labels {
    /// Walks `root` with one of Go's `mark*` callbacks as the `ast.Walk` before-function.
    fn mark(&mut self, t: &Tree<'_>, root: NodeId, sc: usize, how: Mark) {
        let mut stack = vec![root];
        let mut kids = Vec::new();
        while let Some(n) = stack.pop() {
            if !self.visit(t, n, sc, how) {
                continue;
            }
            kids.clear();
            if !matches!(t.node(n), Node::CommentGroup { .. }) {
                t.children(n, &mut kids);
            }
            stack.extend(kids.iter().rev());
        }
    }

    fn visit(&mut self, t: &Tree<'_>, n: NodeId, sc: usize, how: Mark) -> bool {
        match (how, t.node(n)) {
            (Mark::References, Node::File { decls }) => {
                self.process_decls(t, decls, sc, true);
                false
            }
            (Mark::References, Node::Struct { elts, .. }) => {
                self.process_decls(t, elts, sc, false);
                false
            }
            (Mark::References | Mark::LabelReferences, Node::Selector { x, .. }) => {
                self.mark(t, *x, sc, how);
                false
            }
            (Mark::References | Mark::LabelReferences, Node::Ident { name, .. }) => {
                self.mark_reference(sc, t.text(*name));
                true
            }
            (Mark::Strings, Node::BasicLit { value, .. }) => match unquote_simple(t.text(*value)) {
                Some(s) if !needs_quoting(&s) => {
                    self.scopes[sc].names.insert(s, true);
                    true
                }
                _ => false,
            },
            (Mark::Strings, Node::Ident { name, .. }) => {
                self.scopes[sc].bound.insert(t.text(*name).to_owned());
                true
            }
            (
                Mark::Strings,
                Node::List { .. } | Node::Interpolation { .. } | Node::Paren { .. },
            ) => false,
            _ => true,
        }
    }

    fn mark_reference(&mut self, sc: usize, name: &str) {
        let mut c = Some(sc);
        while let Some(i) = c {
            let s = &mut self.scopes[i];
            if let Some(v) = s.names.get_mut(name) {
                *v = false;
            }
            if s.bound.contains(name) {
                break;
            }
            c = s.parent;
        }
    }

    /// The label a field has after any deferred pattern rewrite.
    fn label(&self, t: &Tree<'_>, f: NodeId) -> Option<NodeId> {
        if let Some(&(_, lit)) = self.patterns.iter().rev().find(|(fl, _)| *fl == f) {
            return Some(lit);
        }
        match t.node(f) {
            Node::Field(fd) => fd.label,
            _ => None,
        }
    }

    fn process_decls(&mut self, t: &Tree<'_>, decls: &[NodeId], parent: usize, file: bool) {
        let sc = self.scopes.len();
        self.scopes.push(Scope {
            parent: Some(parent),
            ..Scope::default()
        });
        for &d in decls {
            if let Node::Field(_) = t.node(d) {
                self.simplify_pattern_label(t, d);
                if let Some(l) = self.label(t, d) {
                    self.mark(t, l, sc, Mark::Strings);
                }
            }
        }
        for &d in decls {
            match t.node(d) {
                Node::Field(fd) => {
                    let mut label = self.label(t, d);
                    if let Some(Node::Alias { expr, .. }) = label.map(|l| t.node(l)) {
                        label = Some(*expr);
                    }
                    if let Some(l) = label.filter(|&l| !matches!(t.node(l), Node::Ident { .. })) {
                        self.mark(t, l, sc, Mark::LabelReferences);
                    }
                    if let Some(v) = fd.value {
                        self.mark(t, v, sc, Mark::References);
                    }
                }
                _ => self.mark(t, d, sc, Mark::References),
            }
        }
        for &d in decls {
            let Some(l) = self.label(t, d) else { continue };
            if !matches!(t.node(d), Node::Field(_)) {
                continue;
            }
            let Node::BasicLit { value, .. } = t.node(l) else {
                continue;
            };
            let Some(s) = unquote_simple(t.text(*value)) else {
                continue;
            };
            if self.scopes[sc].names.get(&s) != Some(&true) {
                continue;
            }
            if file && (s == "import" || s == "package") {
                continue;
            }
            self.renames.push((d, l, s));
        }
    }

    fn simplify_pattern_label(&mut self, t: &Tree<'_>, f: NodeId) {
        let Node::Field(fd) = t.node(f) else { return };
        let Some(l) = fd.label else { return };
        let Node::List { elts, .. } = t.node(l) else {
            return;
        };
        if elts.len() != 1 || fd.alias.is_some() || fd.constraint != crate::tree::Constraint::None {
            return;
        }
        let lit = elts[0];
        let Node::BasicLit { value, .. } = t.node(lit) else {
            return;
        };
        if !t.comments(l).is_empty() || !t.comments(lit).is_empty() {
            return;
        }
        if unquote_simple(t.text(*value)).is_none() {
            return;
        }
        self.patterns.push((f, lit));
    }
}
