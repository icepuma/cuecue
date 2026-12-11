//! Go's `astutil.Resolve`: binds each identifier to the declaration it refers to. The scope
//! walk is shared with [`super::sanitize`], as in Go, through [`Hooks`].

use std::collections::HashMap;

use cuecue_format::{Node, NodeId, Pos, Tree};

use super::{PREDECLARED, Refs, ident_name, label_name, parse_import_spec};

pub(crate) type ScopeId = usize;

/// A name bound in a scope: the node a reference resolves to, the declaration binding it
/// (an alias, let clause or field), and for a label alias, the field it labels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) node: Option<NodeId>,
    pub(crate) link: Option<NodeId>,
    pub(crate) field: Option<NodeId>,
}

#[derive(Debug, Default)]
struct Scope {
    outer: Option<ScopeId>,
    node: Option<NodeId>,
    index: HashMap<String, Entry>,
    in_field: bool,
    signature: Option<ScopeId>,
}

/// What a scope walk does with the names it binds and the identifiers it meets (Go's
/// `scope.nameFn` and `scope.identFn`).
pub(crate) trait Hooks {
    /// Called for an identifier; returns whether it was handled (and is not walked).
    fn ident(&mut self, w: &mut Walker<'_, '_>, s: ScopeId, n: NodeId) -> bool;
    /// Called for every name bound.
    fn name(&mut self, _w: &Walker<'_, '_>, _name: &str, _e: Entry) {}
}

/// Go's `scope` tree, built while walking a file.
pub(crate) struct Walker<'t, 'a> {
    pub(crate) t: &'t mut Tree<'a>,
    pub(crate) refs: &'t mut Refs,
    scopes: Vec<Scope>,
    pub(crate) errs: Vec<(Pos, String)>,
}

/// The node `n` unless it is the predeclared sentinel.
pub(crate) fn real<'t>(t: &'t Tree<'_>, n: NodeId) -> Option<&'t Node> {
    (n != PREDECLARED && (n.0 as usize) < t.len()).then(|| t.node(n))
}

pub(crate) fn is_kind(t: &Tree<'_>, n: Option<NodeId>, f: fn(&Node) -> bool) -> bool {
    n.and_then(|n| real(t, n)).is_some_and(f)
}

pub(crate) fn is_import_spec(t: &Tree<'_>, n: Option<NodeId>) -> bool {
    is_kind(t, n, |n| matches!(n, Node::ImportSpec { .. }))
}

impl<'t, 'a> Walker<'t, 'a> {
    pub(crate) fn new(t: &'t mut Tree<'a>, refs: &'t mut Refs) -> Self {
        Walker {
            t,
            refs,
            scopes: Vec::new(),
            errs: Vec::new(),
        }
    }

    /// A root scope, with nothing bound.
    pub(crate) fn root(&mut self) -> ScopeId {
        self.scopes.push(Scope::default());
        self.scopes.len() - 1
    }

    fn errf(&mut self, n: NodeId, msg: String) {
        let p = self.t.pos(n);
        self.errs.push((p, msg));
    }

    fn alloc(&mut self, outer: ScopeId, node: NodeId) -> ScopeId {
        let signature = self.scopes[outer].signature;
        self.scopes.push(Scope {
            outer: Some(outer),
            node: Some(node),
            index: HashMap::new(),
            in_field: false,
            signature,
        });
        self.scopes.len() - 1
    }

    /// Go's `newScope`.
    pub(crate) fn new_scope<H: Hooks>(
        &mut self,
        h: &mut H,
        outer: ScopeId,
        node: NodeId,
        decls: &[NodeId],
    ) -> ScopeId {
        let s = self.alloc(outer, node);
        for &d in decls {
            match self.t.node(d).clone() {
                Node::Field(f) => {
                    let Some(label) = f.label else { continue };
                    if let Node::Alias { ident, expr } = *self.t.node(label) {
                        let name = ident_name(self.t, ident).unwrap_or_default().to_owned();
                        if !matches!(self.t.node(expr), Node::List { .. }) {
                            self.insert(h, s, &name, Some(d), Some(label), None);
                        }
                        if f.alias.is_some() {
                            self.errf(d, "field has both label alias and postfix alias".into());
                        }
                    }
                    if !matches!(self.t.node(label), Node::List { .. })
                        && let Some(a) = f.alias
                    {
                        let al = match self.t.node(a) {
                            Node::PostfixAlias { label, .. } => *label,
                            _ => None,
                        };
                        self.insert_postfix_aliases(h, s, d, al);
                    }
                    if let Ok((name, true)) = label_name(self.t, label) {
                        let mut v = f.value;
                        if let Some(x) = v
                            && let Node::Alias { expr, .. } = self.t.node(x)
                        {
                            v = Some(*expr);
                        }
                        self.insert(h, s, &name, v, Some(d), None);
                    }
                }
                Node::Let { ident, .. } | Node::Alias { ident, .. } => {
                    if let Ok((name, true)) = label_name(self.t, ident) {
                        self.insert(h, s, &name, Some(d), Some(d), None);
                    }
                }
                Node::ImportDecl { specs, .. } => {
                    for spec in specs {
                        let info = parse_import_spec(self.t, spec).unwrap_or_default();
                        self.insert(h, s, &info.ident, Some(spec), Some(spec), None);
                    }
                }
                _ => {}
            }
        }
        s
    }

    /// Go's `newFuncScope`.
    fn new_func_scope<H: Hooks>(&mut self, h: &mut H, outer: ScopeId, func: NodeId) -> ScopeId {
        let s = self.alloc(outer, func);
        let params = match self.t.node(func) {
            Node::Func { params, .. } => params.clone(),
            _ => Vec::new(),
        };
        for p in params {
            let Node::FuncParam(fp) = self.t.node(p).clone() else {
                continue;
            };
            if let Some(a) = fp.alias
                && let Node::PostfixAlias { field, .. } = *self.t.node(a)
                && let Some(name) = ident_name(self.t, field)
                && name != "_"
            {
                let name = name.to_owned();
                self.insert_param(h, s, &name, p);
                continue;
            }
            if let Some(l) = fp.label
                && let Ok((name, true)) = label_name(self.t, l)
            {
                self.insert_param(h, s, &name, p);
            }
        }
        s
    }

    fn insert_param<H: Hooks>(&mut self, h: &mut H, s: ScopeId, name: &str, p: NodeId) {
        if name.is_empty() || name == "_" {
            return;
        }
        if self.scopes[s]
            .index
            .get(name)
            .is_some_and(|e| e.node.is_some())
        {
            self.errf(p, format!("parameter {name:?} redeclared in same scope"));
            return;
        }
        self.insert(h, s, name, Some(p), Some(p), None);
    }

    fn kind(&self, n: Option<NodeId>) -> Option<&Node> {
        n.and_then(|n| real(self.t, n))
    }

    /// Go's `scope.isLet`.
    fn is_let(&self, s: ScopeId, n: Option<NodeId>, link: Option<NodeId>) -> bool {
        if matches!(self.kind(self.scopes[s].node), Some(Node::Field(_))) {
            return true;
        }
        if matches!(self.kind(link), Some(Node::PostfixAlias { .. })) {
            return true;
        }
        matches!(
            self.kind(n),
            Some(Node::Let { .. } | Node::Try { .. } | Node::Alias { .. } | Node::Field(_))
        )
    }

    /// Go's `scope.mustBeUnique`.
    fn must_be_unique(&self, s: ScopeId, n: Option<NodeId>, link: Option<NodeId>) -> bool {
        if matches!(self.kind(self.scopes[s].node), Some(Node::Field(_))) {
            return true;
        }
        if matches!(
            self.kind(link),
            Some(Node::PostfixAlias { .. } | Node::For { .. })
        ) {
            return true;
        }
        matches!(
            self.kind(n),
            Some(
                Node::ImportSpec { .. }
                    | Node::Let { .. }
                    | Node::Try { .. }
                    | Node::Alias { .. }
                    | Node::Field(_)
            )
        )
    }

    /// Go's `scope.insert`.
    pub(crate) fn insert<H: Hooks>(
        &mut self,
        h: &mut H,
        s: ScopeId,
        name: &str,
        n: Option<NodeId>,
        link: Option<NodeId>,
        field: Option<NodeId>,
    ) {
        if name.is_empty() {
            return;
        }
        let e = Entry {
            node: n,
            link,
            field,
        };
        h.name(self, name, e);
        let (outer, _, existing) = self.lookup(s, name);
        if let (Some(outer), Some(_)) = (outer, existing.node) {
            if self.is_let(s, n, link) != self.is_let(outer, existing.node, existing.link) {
                if let Some(n) = n.filter(|&n| n != PREDECLARED) {
                    self.errf(
                        n,
                        format!(
                            "cannot have both alias and field with name {name:?} in same scope"
                        ),
                    );
                }
                return;
            } else if (self.must_be_unique(s, n, link)
                || self.must_be_unique(outer, existing.node, existing.link))
                && outer == s
            {
                if !is_import_spec(self.t, existing.node)
                    && let Some(n) = n.filter(|&n| n != PREDECLARED)
                {
                    self.errf(n, format!("alias {name:?} redeclared in same scope"));
                }
                return;
            }
        }
        self.scopes[s].index.insert(name.to_owned(), e);
    }

    /// Go's `scope.resolveScope`: the scope node binding `name` to `node`, and its entry.
    pub(crate) fn resolve_scope(
        &self,
        mut s: Option<ScopeId>,
        name: &str,
        node: NodeId,
    ) -> Option<(Option<NodeId>, Entry)> {
        while let Some(i) = s {
            if let Some(e) = self.scopes[i].index.get(name)
                && e.node == Some(node)
            {
                return Some((self.scopes[i].node, *e));
            }
            s = self.scopes[i].outer;
        }
        None
    }

    /// Go's `scope.lookup`: the scope binding `name`, the object a reference resolves in,
    /// and the entry.
    pub(crate) fn lookup(
        &self,
        mut s: ScopeId,
        name: &str,
    ) -> (Option<ScopeId>, Option<NodeId>, Entry) {
        if name == "_" {
            return (None, None, Entry::default());
        }
        loop {
            if let Some(e) = self.scopes[s].index.get(name) {
                if is_import_spec(self.t, e.node) {
                    return (Some(s), None, *e);
                }
                let obj = e.field.or(self.scopes[s].node);
                return (Some(s), obj, *e);
            }
            match self.scopes[s].outer {
                Some(o) => s = o,
                None => return (None, None, Entry::default()),
            }
        }
    }

    /// Go's `insertPostfixAliases`.
    fn insert_postfix_aliases<H: Hooks>(
        &mut self,
        h: &mut H,
        s: ScopeId,
        x: NodeId,
        expr: Option<NodeId>,
    ) {
        let Node::Field(f) = self.t.node(x) else {
            return;
        };
        let Some(a) = f.alias else { return };
        let Node::PostfixAlias { label, field, .. } = *self.t.node(a) else {
            return;
        };
        let fname = ident_name(self.t, field).unwrap_or_default().to_owned();
        let has_field = fname != "_";
        let Some(label) = label else {
            if has_field {
                self.insert(h, s, &fname, Some(x), Some(a), None);
            } else {
                self.errf(
                    a,
                    format!("single postfix alias {fname:?} field cannot be the blank identifier"),
                );
            }
            return;
        };
        let lname = ident_name(self.t, label).unwrap_or_default().to_owned();
        let has_label = lname != "_";
        if !has_field && !has_label {
            self.errf(
                a,
                "both label and field in postfix alias cannot be the blank identifier".into(),
            );
            return;
        }
        if has_label {
            self.insert(h, s, &lname, expr, Some(a), Some(x));
        }
        if has_field {
            self.insert(h, s, &fname, Some(x), Some(a), None);
        }
    }

    /// Go's `ast.Walk(n, s.Before, nil)`.
    pub(crate) fn walk<H: Hooks>(&mut self, h: &mut H, n: NodeId, s: ScopeId) {
        if self.before(h, n, s) {
            let mut kids = Vec::new();
            self.t.children(n, &mut kids);
            for k in kids {
                self.walk(h, k, s);
            }
        }
    }

    /// Go's `scope.Before`.
    fn before<H: Hooks>(&mut self, h: &mut H, n: NodeId, s: ScopeId) -> bool {
        match self.t.node(n).clone() {
            Node::File { decls: elts } | Node::Struct { elts, .. } => {
                let s = self.new_scope(h, s, n, &elts);
                for d in elts {
                    self.walk(h, d, s);
                }
                false
            }
            Node::Func {
                params, ret, body, ..
            } => {
                if params.is_empty() {
                    if let Some(r) = ret {
                        self.walk(h, r, s);
                    }
                } else {
                    let cs = self.new_func_scope(h, s, n);
                    self.scopes[cs].signature = Some(cs);
                    for p in params {
                        if let Node::FuncParam(fp) = self.t.node(p).clone() {
                            if let Some(v) = fp.value {
                                self.walk(h, v, cs);
                            }
                            if let Some(d) = fp.default {
                                self.walk(h, d, cs);
                            }
                        }
                    }
                    if let Some(r) = ret {
                        self.walk(h, r, cs);
                    }
                }
                if let Some(b) = body {
                    let s = self.new_func_scope(h, s, n);
                    self.walk(h, b, s);
                }
                false
            }
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => {
                let inner = self.scope_clauses(h, s, &clauses);
                self.walk(h, value, inner);
                if let Some(f) = fallback
                    && let Node::Fallback { body, .. } = *self.t.node(f)
                {
                    self.walk(h, body, s);
                }
                false
            }
            Node::Field(f) => {
                let mut s = s;
                let Some(label) = f.label else { return false };
                let (alias, l) = match *self.t.node(label) {
                    Node::Alias { expr, .. } => (Some(label), expr),
                    _ => (None, label),
                };
                match self.t.node(l).clone() {
                    Node::Paren { .. } | Node::Interpolation { .. } => self.walk(h, l, s),
                    Node::List { elts, .. } if elts.len() == 1 => {
                        s = self.new_scope(h, s, n, &[]);
                        if let Some(a) = alias
                            && let Node::Alias { ident, .. } = *self.t.node(a)
                            && let Ok((name, _)) = label_name(self.t, ident)
                            && !name.is_empty()
                        {
                            self.insert(h, s, &name, Some(n), Some(a), None);
                        }
                        let mut expr = elts[0];
                        if let Node::Alias { ident, expr: e } = *self.t.node(expr) {
                            if f.alias.is_some() {
                                self.errf(
                                    n,
                                    "pattern constraint has both label alias and postfix alias"
                                        .into(),
                                );
                            }
                            let a = expr;
                            expr = e;
                            let name = ident_name(self.t, ident).unwrap_or_default().to_owned();
                            self.insert(h, s, &name, Some(e), Some(a), Some(n));
                        } else {
                            self.insert_postfix_aliases(h, s, n, Some(expr));
                        }
                        self.check_label_refs(expr, s);
                        self.walk(h, expr, s);
                    }
                    _ => {}
                }
                if let Some(mut v) = f.value {
                    if let Node::Alias { ident, expr } = *self.t.node(v) {
                        s = self.new_scope(h, s, n, &[]);
                        let name = ident_name(self.t, ident).unwrap_or_default().to_owned();
                        self.insert(h, s, &name, Some(v), Some(n), None);
                        v = expr;
                    }
                    self.scopes[s].in_field = true;
                    self.walk(h, v, s);
                    self.scopes[s].in_field = false;
                }
                false
            }
            Node::Let { ident, expr, .. } => {
                self.walk_shadowed(h, s, ident, expr, true);
                false
            }
            Node::Alias { ident, expr } => {
                self.walk_shadowed(h, s, ident, expr, false);
                false
            }
            Node::ImportSpec { .. } => false,
            Node::Selector { x, .. } => {
                self.walk(h, x, s);
                false
            }
            Node::Ident { .. } => {
                if self.scopes[s].signature.is_some() && self.reserved_param(s, n) {
                    return false;
                }
                !h.ident(self, s, n)
            }
            _ => true,
        }
    }

    /// The `LetClause` and `Alias` cases of `Before`: the value is walked without the name
    /// it binds, which is restored after.
    fn walk_shadowed<H: Hooks>(
        &mut self,
        h: &mut H,
        s: ScopeId,
        ident: NodeId,
        expr: NodeId,
        in_field: bool,
    ) {
        let name = ident_name(self.t, ident).unwrap_or_default().to_owned();
        let saved = self.scopes[s].index.remove(&name).unwrap_or_default();
        if in_field {
            self.scopes[s].in_field = true;
        }
        self.walk(h, expr, s);
        if in_field {
            self.scopes[s].in_field = false;
        }
        self.scopes[s].index.insert(name, saved);
    }

    /// Reports references in a pattern constraint to the fields it would match against.
    fn check_label_refs(&mut self, expr: NodeId, s: ScopeId) {
        let mut idents = Vec::new();
        self.t.walk(expr, &mut |_, _| true, &mut |t, n| {
            if let Node::Ident { name, .. } = t.node(n) {
                idents.push((n, t.text(*name).to_owned()));
            }
        });
        for (n, name) in idents {
            let mut sc = Some(s);
            while let Some(i) = sc {
                if self.scopes[i].in_field {
                    break;
                }
                if self.scopes[i].index.contains_key(&name) {
                    self.errf(
                        n,
                        format!(
                            "reference {name:?} in label expression refers to field against which it would be matched"
                        ),
                    );
                }
                sc = self.scopes[i].outer;
            }
        }
    }

    /// Go's `scope.reservedParam`.
    fn reserved_param(&mut self, s: ScopeId, x: NodeId) -> bool {
        let Ok((name, true)) = label_name(self.t, x) else {
            return false;
        };
        let (p, _, e) = self.lookup(s, &name);
        if is_kind(self.t, e.node, |n| matches!(n, Node::FuncParam(_)))
            && p.is_some_and(|p| self.scopes[p].signature == Some(p))
        {
            self.errf(
                x,
                format!(
                    "cannot refer to parameter {name:?} in a parameter constraint or return type"
                ),
            );
            return true;
        }
        false
    }

    /// Go's `scopeClauses`.
    fn scope_clauses<H: Hooks>(
        &mut self,
        h: &mut H,
        mut s: ScopeId,
        clauses: &[NodeId],
    ) -> ScopeId {
        for &c in clauses {
            match *self.t.node(c) {
                Node::For {
                    key, value, source, ..
                } => {
                    self.walk(h, source, s);
                    s = self.new_scope(h, s, c, &[]);
                    if let Some(k) = key {
                        let name = ident_name(self.t, k).unwrap_or_default().to_owned();
                        self.insert(h, s, &name, Some(k), Some(c), None);
                    }
                    let name = ident_name(self.t, value).unwrap_or_default().to_owned();
                    self.insert(h, s, &name, Some(value), Some(c), None);
                }
                Node::Let { ident, expr, .. }
                | Node::Try {
                    ident: Some(ident),
                    expr: Some(expr),
                    ..
                } => {
                    self.walk(h, expr, s);
                    s = self.new_scope(h, s, c, &[]);
                    let name = ident_name(self.t, ident).unwrap_or_default().to_owned();
                    self.insert(h, s, &name, Some(ident), Some(c), None);
                }
                _ => self.walk(h, c, s),
            }
        }
        s
    }
}

/// Go's `resolveIdent`.
struct ResolveHooks {
    unresolved: Vec<NodeId>,
}

impl Hooks for ResolveHooks {
    fn ident(&mut self, w: &mut Walker<'_, '_>, s: ScopeId, x: NodeId) -> bool {
        let Ok((name, true)) = label_name(w.t, x) else {
            return false;
        };
        let (_, obj, e) = w.lookup(s, &name);
        let Some(node) = e.node else {
            self.unresolved.push(x);
            return true;
        };
        match w.refs.node(x) {
            None => {
                w.refs.set_node(x, Some(node));
                w.refs.set_scope(x, obj);
            }
            Some(n) if n == node => w.refs.set_scope(x, obj),
            Some(n) => {
                let r = w.resolve_scope(Some(s), &name, n);
                if r.is_none() {
                    self.unresolved.push(x);
                }
                w.refs.set_scope(x, r.and_then(|r| r.0));
            }
        }
        true
    }
}

/// Go's `astutil.Resolve`: resolves the identifiers of the tree rooted at `root` into
/// `refs`, and returns those that do not resolve.
pub fn resolve(t: &mut Tree<'_>, root: NodeId, refs: &mut Refs) -> Vec<NodeId> {
    let mut w = Walker::new(t, refs);
    let s = w.root();
    let mut h = ResolveHooks {
        unresolved: Vec::new(),
    };
    w.walk(&mut h, root, s);
    h.unresolved
}
