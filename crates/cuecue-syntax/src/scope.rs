//! Go's `astutil.Resolve` scope walk. `parser.ParseFile` runs it on every file, and its errors
//! are parse errors ([`resolve_errors`]). Tools that resolve or sanitize rewritten trees
//! run the same walk over their own tree through [`ScopeTree`] and [`Hooks`].

use std::collections::HashMap;
use std::hash::Hash;

use crate::ast::{Ast, Clause, Decl, ExprId, ExprKind, Field, Ident, Label};
use crate::literal::is_valid_ident;

pub type ScopeId = usize;

/// The kinds of node the scope walk tells apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Field,
    Let,
    Try,
    Alias,
    PostfixAlias,
    For,
    ImportSpec,
    FuncParam,
    List,
    Other,
}

/// What the scope walk sees of a node.
#[derive(Clone, Debug)]
pub enum View<N> {
    /// A file or struct literal, with its declarations.
    Scope(Vec<N>),
    /// A field: its label (possibly an [`View::Alias`] `X=label`), postfix alias and value.
    Field {
        label: Option<N>,
        alias: Option<N>,
        value: Option<N>,
    },
    /// `ident=expr`.
    Alias {
        ident: N,
        expr: N,
    },
    /// `~field` or `~(label, field)`.
    PostfixAlias {
        label: Option<N>,
        field: N,
    },
    /// A `let` declaration or clause.
    Let {
        ident: N,
        expr: N,
    },
    /// A `try` clause.
    Try {
        ident: Option<N>,
        expr: Option<N>,
    },
    /// A `for` clause.
    For {
        key: Option<N>,
        value: N,
        source: N,
    },
    /// A comprehension; `fallback` is the body of its `else`/`otherwise`.
    Comprehension {
        clauses: Vec<N>,
        value: N,
        fallback: Option<N>,
    },
    Func {
        params: Vec<N>,
        ret: Option<N>,
        body: Option<N>,
    },
    FuncParam {
        label: Option<N>,
        alias: Option<N>,
        value: Option<N>,
        default: Option<N>,
    },
    /// An import declaration, with its specs.
    ImportDecl(Vec<N>),
    ImportSpec,
    List(Vec<N>),
    Paren,
    Interpolation,
    Selector(N),
    Ident,
    /// Anything else, walked through its children.
    Other,
}

/// A tree the scope walk runs over.
pub trait ScopeTree {
    type Id: Copy + Eq + Hash;
    fn kind(&self, n: Self::Id) -> Kind;
    fn view(&self, n: Self::Id) -> View<Self::Id>;
    /// The children of `n`, in the order of Go's `ast.Walk`.
    fn children(&self, n: Self::Id, out: &mut Vec<Self::Id>);
    /// The name of an identifier.
    fn ident_name(&self, n: Self::Id) -> Option<String>;
    /// Go's `ast.LabelName` of a label that is an identifier (behind an alias `X=label`).
    fn label_ident(&self, n: Self::Id) -> Option<String>;
    /// The name an import spec binds.
    fn import_ident(&self, spec: Self::Id) -> String;
    /// Whether `n` is a node of the tree, not a sentinel standing for a predeclared name.
    fn is_real(&self, _n: Self::Id) -> bool {
        true
    }
}

/// A name bound in a scope: the node a reference resolves to, the declaration binding it
/// (an alias, let clause or field), and for a label alias, the field it labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<N> {
    pub node: Option<N>,
    pub link: Option<N>,
    pub field: Option<N>,
}

impl<N> Default for Entry<N> {
    fn default() -> Self {
        Entry {
            node: None,
            link: None,
            field: None,
        }
    }
}

/// The scope node binding a name, and its entry.
pub type Bound<N> = (Option<N>, Entry<N>);

struct Scope<N> {
    outer: Option<ScopeId>,
    node: Option<N>,
    index: HashMap<String, Entry<N>>,
    in_field: bool,
    signature: Option<ScopeId>,
}

/// What a scope walk does with the names it binds and the identifiers it meets (Go's
/// `scope.nameFn` and `scope.identFn`).
pub trait Hooks<T: ScopeTree> {
    /// Called for an identifier; returns whether it was handled (and is not walked).
    fn ident(&mut self, w: &mut Walker<'_, T>, s: ScopeId, n: T::Id) -> bool;
    /// Called for every name bound.
    fn name(&mut self, _w: &Walker<'_, T>, _name: &str, _e: Entry<T::Id>) {}
}

/// Go's `scope` tree, built while walking a file.
pub struct Walker<'t, T: ScopeTree> {
    pub t: &'t mut T,
    scopes: Vec<Scope<T::Id>>,
    /// The errors found, at the nodes they are reported at, in the order Go reports them.
    pub errs: Vec<(T::Id, String)>,
}

impl<T: ScopeTree> std::fmt::Debug for Walker<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Walker")
            .field("scopes", &self.scopes.len())
            .field("errs", &self.errs.len())
            .finish_non_exhaustive()
    }
}

impl<'t, T: ScopeTree> Walker<'t, T> {
    pub fn new(t: &'t mut T) -> Self {
        Walker {
            t,
            scopes: Vec::new(),
            errs: Vec::new(),
        }
    }

    /// A root scope, with nothing bound.
    pub fn root(&mut self) -> ScopeId {
        self.scopes.push(Scope {
            outer: None,
            node: None,
            index: HashMap::new(),
            in_field: false,
            signature: None,
        });
        self.scopes.len() - 1
    }

    fn errf(&mut self, n: T::Id, msg: String) {
        self.errs.push((n, msg));
    }

    fn alloc(&mut self, outer: ScopeId, node: T::Id) -> ScopeId {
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

    fn name_of(&self, n: T::Id) -> String {
        self.t.ident_name(n).unwrap_or_default()
    }

    /// Go's `newScope`.
    pub fn new_scope<H: Hooks<T>>(
        &mut self,
        h: &mut H,
        outer: ScopeId,
        node: T::Id,
        decls: &[T::Id],
    ) -> ScopeId {
        let s = self.alloc(outer, node);
        for &d in decls {
            match self.t.view(d) {
                View::Field {
                    label,
                    alias,
                    value,
                } => {
                    let Some(label) = label else { continue };
                    if let View::Alias { ident, expr } = self.t.view(label) {
                        let name = self.name_of(ident);
                        if self.t.kind(expr) != Kind::List {
                            self.insert(h, s, &name, Some(d), Some(label), None);
                        }
                        if alias.is_some() {
                            self.errf(d, "field has both label alias and postfix alias".into());
                        }
                    }
                    if self.t.kind(label) != Kind::List
                        && let Some(a) = alias
                    {
                        let al = match self.t.view(a) {
                            View::PostfixAlias { label, .. } => label,
                            _ => None,
                        };
                        self.insert_postfix_aliases(h, s, d, al);
                    }
                    if let Some(name) = self.t.label_ident(label) {
                        let mut v = value;
                        if let Some(x) = v
                            && let View::Alias { expr, .. } = self.t.view(x)
                        {
                            v = Some(expr);
                        }
                        self.insert(h, s, &name, v, Some(d), None);
                    }
                }
                View::Let { ident, .. } | View::Alias { ident, .. } => {
                    if let Some(name) = self.t.label_ident(ident) {
                        self.insert(h, s, &name, Some(d), Some(d), None);
                    }
                }
                View::ImportDecl(specs) => {
                    for spec in specs {
                        let name = self.t.import_ident(spec);
                        self.insert(h, s, &name, Some(spec), Some(spec), None);
                    }
                }
                _ => {}
            }
        }
        s
    }

    /// Go's `newFuncScope`.
    fn new_func_scope<H: Hooks<T>>(&mut self, h: &mut H, outer: ScopeId, func: T::Id) -> ScopeId {
        let s = self.alloc(outer, func);
        let View::Func { params, .. } = self.t.view(func) else {
            return s;
        };
        for p in params {
            let View::FuncParam { label, alias, .. } = self.t.view(p) else {
                continue;
            };
            if let Some(a) = alias
                && let View::PostfixAlias { field, .. } = self.t.view(a)
                && let Some(name) = self.t.ident_name(field)
                && name != "_"
            {
                self.insert_param(h, s, &name, p);
                continue;
            }
            if let Some(l) = label
                && let Some(name) = self.t.label_ident(l)
            {
                self.insert_param(h, s, &name, p);
            }
        }
        s
    }

    fn insert_param<H: Hooks<T>>(&mut self, h: &mut H, s: ScopeId, name: &str, p: T::Id) {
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

    fn kind(&self, n: Option<T::Id>) -> Kind {
        n.filter(|&n| self.t.is_real(n))
            .map_or(Kind::Other, |n| self.t.kind(n))
    }

    /// Go's `scope.isLet`.
    fn is_let(&self, s: ScopeId, n: Option<T::Id>, link: Option<T::Id>) -> bool {
        self.kind(self.scopes[s].node) == Kind::Field
            || self.kind(link) == Kind::PostfixAlias
            || matches!(
                self.kind(n),
                Kind::Let | Kind::Try | Kind::Alias | Kind::Field
            )
    }

    /// Go's `scope.mustBeUnique`.
    fn must_be_unique(&self, s: ScopeId, n: Option<T::Id>, link: Option<T::Id>) -> bool {
        self.kind(self.scopes[s].node) == Kind::Field
            || matches!(self.kind(link), Kind::PostfixAlias | Kind::For)
            || matches!(
                self.kind(n),
                Kind::ImportSpec | Kind::Let | Kind::Try | Kind::Alias | Kind::Field
            )
    }

    /// Whether `n` is an import spec.
    pub fn is_import_spec(&self, n: Option<T::Id>) -> bool {
        self.kind(n) == Kind::ImportSpec
    }

    /// Go's `scope.insert`.
    pub fn insert<H: Hooks<T>>(
        &mut self,
        h: &mut H,
        s: ScopeId,
        name: &str,
        n: Option<T::Id>,
        link: Option<T::Id>,
        field: Option<T::Id>,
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
            let real = n.filter(|&n| self.t.is_real(n));
            if self.is_let(s, n, link) != self.is_let(outer, existing.node, existing.link) {
                if let Some(n) = real {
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
                if !self.is_import_spec(existing.node)
                    && let Some(n) = real
                {
                    self.errf(n, format!("alias {name:?} redeclared in same scope"));
                }
                return;
            }
        }
        self.scopes[s].index.insert(name.to_owned(), e);
    }

    /// Go's `scope.resolveScope`: the scope node binding `name` to `node`, and its entry.
    pub fn resolve_scope(
        &self,
        mut s: Option<ScopeId>,
        name: &str,
        node: T::Id,
    ) -> Option<Bound<T::Id>> {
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
    pub fn lookup(
        &self,
        mut s: ScopeId,
        name: &str,
    ) -> (Option<ScopeId>, Option<T::Id>, Entry<T::Id>) {
        if name == "_" {
            return (None, None, Entry::default());
        }
        loop {
            if let Some(e) = self.scopes[s].index.get(name) {
                if self.is_import_spec(e.node) {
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
    fn insert_postfix_aliases<H: Hooks<T>>(
        &mut self,
        h: &mut H,
        s: ScopeId,
        x: T::Id,
        expr: Option<T::Id>,
    ) {
        let View::Field { alias: Some(a), .. } = self.t.view(x) else {
            return;
        };
        let View::PostfixAlias { label, field } = self.t.view(a) else {
            return;
        };
        let fname = self.name_of(field);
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
        let lname = self.name_of(label);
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
    pub fn walk<H: Hooks<T>>(&mut self, h: &mut H, n: T::Id, s: ScopeId) {
        crate::parser::grow(|| self.walk_inner(h, n, s));
    }

    fn walk_inner<H: Hooks<T>>(&mut self, h: &mut H, n: T::Id, s: ScopeId) {
        if self.before(h, n, s) {
            let mut kids = Vec::new();
            self.t.children(n, &mut kids);
            for k in kids {
                self.walk(h, k, s);
            }
        }
    }

    /// Go's `scope.Before`.
    fn before<H: Hooks<T>>(&mut self, h: &mut H, n: T::Id, s: ScopeId) -> bool {
        match self.t.view(n) {
            View::Scope(elts) => {
                let s = self.new_scope(h, s, n, &elts);
                for d in elts {
                    self.walk(h, d, s);
                }
                false
            }
            View::Func { params, ret, body } => {
                if params.is_empty() {
                    if let Some(r) = ret {
                        self.walk(h, r, s);
                    }
                } else {
                    let cs = self.new_func_scope(h, s, n);
                    self.scopes[cs].signature = Some(cs);
                    for p in params {
                        if let View::FuncParam { value, default, .. } = self.t.view(p) {
                            if let Some(v) = value {
                                self.walk(h, v, cs);
                            }
                            if let Some(d) = default {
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
            View::Comprehension {
                clauses,
                value,
                fallback,
            } => {
                let inner = self.scope_clauses(h, s, &clauses);
                self.walk(h, value, inner);
                if let Some(f) = fallback {
                    self.walk(h, f, s);
                }
                false
            }
            View::Field {
                label,
                alias,
                value,
            } => {
                self.before_field(h, n, s, label, alias, value);
                false
            }
            View::Let { ident, expr } => {
                self.walk_shadowed(h, s, ident, expr, true);
                false
            }
            View::Alias { ident, expr } => {
                self.walk_shadowed(h, s, ident, expr, false);
                false
            }
            View::ImportSpec => false,
            View::Selector(x) => {
                self.walk(h, x, s);
                false
            }
            View::Ident => {
                if self.scopes[s].signature.is_some() && self.reserved_param(s, n) {
                    return false;
                }
                !h.ident(self, s, n)
            }
            _ => true,
        }
    }

    /// The `Field` case of `Before`.
    fn before_field<H: Hooks<T>>(
        &mut self,
        h: &mut H,
        n: T::Id,
        s: ScopeId,
        label: Option<T::Id>,
        postfix: Option<T::Id>,
        value: Option<T::Id>,
    ) {
        let mut s = s;
        let Some(label) = label else { return };
        let (alias, bare) = match self.t.view(label) {
            View::Alias { expr, .. } => (Some(label), expr),
            _ => (None, label),
        };
        match self.t.view(bare) {
            View::Paren | View::Interpolation => self.walk(h, bare, s),
            View::List(elts) if elts.len() == 1 => {
                s = self.new_scope(h, s, n, &[]);
                if let Some(a) = alias
                    && let View::Alias { ident, .. } = self.t.view(a)
                    && let Some(name) = self.t.label_ident(ident)
                    && !name.is_empty()
                {
                    self.insert(h, s, &name, Some(n), Some(a), None);
                }
                let mut expr = elts[0];
                if let View::Alias { ident, expr: e } = self.t.view(expr) {
                    if postfix.is_some() {
                        self.errf(
                            n,
                            "pattern constraint has both label alias and postfix alias".into(),
                        );
                    }
                    let a = expr;
                    expr = e;
                    let name = self.name_of(ident);
                    self.insert(h, s, &name, Some(e), Some(a), Some(n));
                } else {
                    self.insert_postfix_aliases(h, s, n, Some(expr));
                }
                self.check_label_refs(expr, s);
                self.walk(h, expr, s);
            }
            _ => {}
        }
        if let Some(mut v) = value {
            if let View::Alias { ident, expr } = self.t.view(v) {
                s = self.new_scope(h, s, n, &[]);
                let name = self.name_of(ident);
                self.insert(h, s, &name, Some(v), Some(n), None);
                v = expr;
            }
            self.scopes[s].in_field = true;
            self.walk(h, v, s);
            self.scopes[s].in_field = false;
        }
    }

    /// The `LetClause` and `Alias` cases of `Before`: the value is walked without the name
    /// it binds, which is restored after.
    fn walk_shadowed<H: Hooks<T>>(
        &mut self,
        h: &mut H,
        s: ScopeId,
        ident: T::Id,
        expr: T::Id,
        in_field: bool,
    ) {
        let name = self.name_of(ident);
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
    fn check_label_refs(&mut self, expr: T::Id, s: ScopeId) {
        let mut idents = Vec::new();
        let mut stack = vec![expr];
        while let Some(n) = stack.pop() {
            if let Some(name) = self.t.ident_name(n) {
                idents.push((n, name));
            }
            let mut kids = Vec::new();
            self.t.children(n, &mut kids);
            stack.extend(kids.into_iter().rev());
        }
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
    fn reserved_param(&mut self, s: ScopeId, x: T::Id) -> bool {
        let Some(name) = self.t.label_ident(x) else {
            return false;
        };
        let (p, _, e) = self.lookup(s, &name);
        if self.kind(e.node) == Kind::FuncParam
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
    fn scope_clauses<H: Hooks<T>>(
        &mut self,
        h: &mut H,
        mut s: ScopeId,
        clauses: &[T::Id],
    ) -> ScopeId {
        for &c in clauses {
            match self.t.view(c) {
                View::For { key, value, source } => {
                    self.walk(h, source, s);
                    s = self.new_scope(h, s, c, &[]);
                    if let Some(k) = key {
                        let name = self.name_of(k);
                        self.insert(h, s, &name, Some(k), Some(c), None);
                    }
                    let name = self.name_of(value);
                    self.insert(h, s, &name, Some(value), Some(c), None);
                }
                View::Let { ident, expr }
                | View::Try {
                    ident: Some(ident),
                    expr: Some(expr),
                } => {
                    self.walk(h, expr, s);
                    s = self.new_scope(h, s, c, &[]);
                    let name = self.name_of(ident);
                    self.insert(h, s, &name, Some(ident), Some(c), None);
                }
                _ => self.walk(h, c, s),
            }
        }
        s
    }
}

/// A node of an [`Ast`] as the scope walk sees it. Declarations, clauses, parameters and
/// import specs are addressed by their index in the arenas of the [`Ast`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AstNode {
    File,
    /// All import specs of the file, as one import declaration.
    Imports,
    Import(u32),
    /// A field or `let` declaration.
    Decl(u32),
    /// An embedding declaration.
    Embed(u32),
    Expr(ExprId),
    /// An identifier: its symbol and start offset.
    Ident(u32, u32),
    /// The label `X=label` of a field.
    LabelAlias(u32),
    /// The label `(expr)` of a field.
    Dynamic(u32),
    /// The label `[expr]` of a field.
    Pattern(u32),
    /// An unparsable label.
    BadLabel(u32),
    /// The postfix alias of a field.
    Postfix(u32),
    Clause(u32),
    Param(u32),
    /// The postfix alias of a parameter.
    ParamPostfix(u32),
}

/// The arena indices of `s`.
fn ids<T>(s: crate::ast::Slice<T>) -> std::ops::Range<u32> {
    s.start..s.start + s.len
}

fn ident(id: Ident) -> AstNode {
    AstNode::Ident(id.name.0, id.span.start)
}

/// An [`Ast`] with its source, as the scope walk reads it.
#[derive(Debug)]
pub struct AstScope<'a> {
    pub ast: &'a Ast,
    pub src: &'a str,
}

impl std::ops::Deref for AstScope<'_> {
    type Target = Ast;
    fn deref(&self) -> &Ast {
        self.ast
    }
}

impl ScopeTree for AstScope<'_> {
    type Id = AstNode;

    fn kind(&self, n: AstNode) -> Kind {
        match n {
            AstNode::Import(_) => Kind::ImportSpec,
            AstNode::Decl(i) => match self.decls[i as usize] {
                Decl::Field(_) => Kind::Field,
                Decl::Let { .. } => Kind::Let,
                _ => Kind::Other,
            },
            AstNode::Expr(e) => match self[e].kind {
                ExprKind::Alias { .. } => Kind::Alias,
                ExprKind::List { .. } => Kind::List,
                _ => Kind::Other,
            },
            AstNode::LabelAlias(_) => Kind::Alias,
            AstNode::Pattern(_) => Kind::List,
            AstNode::Postfix(_) | AstNode::ParamPostfix(_) => Kind::PostfixAlias,
            AstNode::Clause(i) => match self.clauses[i as usize] {
                Clause::For { .. } => Kind::For,
                Clause::Let { .. } => Kind::Let,
                Clause::Try { .. } => Kind::Try,
                Clause::If { .. } => Kind::Other,
            },
            AstNode::Param(_) => Kind::FuncParam,
            _ => Kind::Other,
        }
    }

    fn view(&self, n: AstNode) -> View<AstNode> {
        match n {
            AstNode::File => {
                let mut v = Vec::new();
                self.children(n, &mut v);
                View::Scope(v)
            }
            AstNode::Imports => {
                View::ImportDecl(ids(self.file.imports).map(AstNode::Import).collect())
            }
            AstNode::Import(_) => View::ImportSpec,
            AstNode::Decl(i) => match self.decls[i as usize] {
                Decl::Field(f) => View::Field {
                    label: Some(self.field_label(i)),
                    alias: f.postfix_alias.map(|_| AstNode::Postfix(i)),
                    value: Some(AstNode::Expr(f.value)),
                },
                Decl::Let {
                    ident: id, expr, ..
                } => View::Let {
                    ident: ident(id),
                    expr: AstNode::Expr(expr),
                },
                _ => View::Other,
            },
            AstNode::LabelAlias(i) => match self.decls[i as usize] {
                Decl::Field(Field { alias: Some(a), .. }) => View::Alias {
                    ident: ident(a),
                    expr: self.bare_label(i),
                },
                _ => View::Other,
            },
            AstNode::Dynamic(_) => View::Paren,
            AstNode::Pattern(i) => match self.decls[i as usize] {
                Decl::Field(Field {
                    label: Label::Pattern(e),
                    ..
                }) => View::List(vec![AstNode::Expr(e)]),
                _ => View::Other,
            },
            AstNode::Postfix(i) => match self.decls[i as usize] {
                Decl::Field(Field {
                    postfix_alias: Some(a),
                    ..
                }) => View::PostfixAlias {
                    label: a.label.map(ident),
                    field: ident(a.field),
                },
                _ => View::Other,
            },
            AstNode::ParamPostfix(i) => match self.params[i as usize].alias {
                Some(a) => View::PostfixAlias {
                    label: a.label.map(ident),
                    field: ident(a.field),
                },
                None => View::Other,
            },
            AstNode::Ident(..) => View::Ident,
            AstNode::Clause(i) => match self.clauses[i as usize] {
                Clause::For {
                    key, value, source, ..
                } => View::For {
                    key: key.map(ident),
                    value: ident(value),
                    source: AstNode::Expr(source),
                },
                Clause::Let {
                    ident: id, expr, ..
                } => View::Let {
                    ident: ident(id),
                    expr: AstNode::Expr(expr),
                },
                Clause::Try { binding, .. } => View::Try {
                    ident: binding.map(|b| ident(b.0)),
                    expr: binding.map(|b| AstNode::Expr(b.1)),
                },
                Clause::If { .. } => View::Other,
            },
            AstNode::Param(i) => {
                let p = self.params[i as usize];
                View::FuncParam {
                    label: p.label.map(ident),
                    alias: p.alias.map(|_| AstNode::ParamPostfix(i)),
                    value: Some(AstNode::Expr(p.value)),
                    default: p.default.map(AstNode::Expr),
                }
            }
            AstNode::Expr(e) => self.expr_view(e),
            AstNode::Embed(_) | AstNode::BadLabel(_) => View::Other,
        }
    }

    fn children(&self, n: AstNode, out: &mut Vec<AstNode>) {
        let ex = AstNode::Expr;
        match n {
            AstNode::File => {
                if !self.file.imports.is_empty() {
                    out.push(AstNode::Imports);
                }
                out.extend(ids(self.file.decls).filter_map(|i| self.decl_node(i)));
            }
            AstNode::Imports => {
                out.extend(ids(self.file.imports).map(AstNode::Import));
            }
            AstNode::Decl(i) => match self.decls[i as usize] {
                Decl::Field(f) => {
                    out.push(self.field_label(i));
                    if f.postfix_alias.is_some() {
                        out.push(AstNode::Postfix(i));
                    }
                    out.push(ex(f.value));
                }
                Decl::Let {
                    ident: id, expr, ..
                } => out.extend([ident(id), ex(expr)]),
                _ => {}
            },
            AstNode::Embed(i) => {
                if let Decl::Embed(e) = self.decls[i as usize] {
                    out.push(ex(e));
                }
            }
            AstNode::LabelAlias(i) => {
                if let Decl::Field(Field { alias: Some(a), .. }) = self.decls[i as usize] {
                    out.push(ident(a));
                }
                out.push(self.bare_label(i));
            }
            AstNode::Dynamic(i) | AstNode::Pattern(i) => {
                if let Decl::Field(Field {
                    label: Label::Dynamic(e) | Label::Pattern(e),
                    ..
                }) = self.decls[i as usize]
                {
                    out.push(ex(e));
                }
            }
            AstNode::Postfix(_) | AstNode::ParamPostfix(_) => {
                if let View::PostfixAlias { label, field } = self.view(n) {
                    out.extend(label);
                    out.push(field);
                }
            }
            AstNode::Clause(i) => match self.clauses[i as usize] {
                Clause::For {
                    key, value, source, ..
                } => {
                    out.extend(key.map(ident));
                    out.extend([ident(value), ex(source)]);
                }
                Clause::If { condition, .. } => out.push(ex(condition)),
                Clause::Let {
                    ident: id, expr, ..
                } => out.extend([ident(id), ex(expr)]),
                Clause::Try { binding, .. } => {
                    if let Some((id, e)) = binding {
                        out.extend([ident(id), ex(e)]);
                    }
                }
            },
            AstNode::Param(i) => {
                let p = self.params[i as usize];
                out.extend(p.label.map(ident));
                if p.alias.is_some() {
                    out.push(AstNode::ParamPostfix(i));
                }
                out.push(ex(p.value));
                out.extend(p.default.map(ex));
            }
            AstNode::Expr(e) => self.expr_children(e, out),
            AstNode::Import(_) | AstNode::Ident(..) | AstNode::BadLabel(_) => {}
        }
    }

    fn ident_name(&self, n: AstNode) -> Option<String> {
        match n {
            AstNode::Ident(sym, _) => Some(self.name(crate::ast::Symbol(sym)).to_owned()),
            AstNode::Expr(e) => match self[e].kind {
                ExprKind::Ident(sym) => Some(self.name(sym).to_owned()),
                _ => None,
            },
            _ => None,
        }
    }

    fn label_ident(&self, n: AstNode) -> Option<String> {
        let n = match n {
            AstNode::LabelAlias(i) => self.bare_label(i),
            n => n,
        };
        let name = self.ident_name(n)?;
        // Go's parser makes `null`, `true` and `false` labels literals, which `LabelName`
        // takes as identifiers.
        (is_valid_ident(&name) || matches!(name.as_str(), "null" | "true" | "false"))
            .then_some(name)
    }

    fn import_ident(&self, spec: AstNode) -> String {
        let AstNode::Import(i) = spec else {
            return String::new();
        };
        let s = self.imports[i as usize];
        match s.name {
            Some(id) => self.name(id.name).to_owned(),
            None => {
                go_unquote(s.path.text(self.src)).map_or_else(String::new, |p| import_qualifier(&p))
            }
        }
    }
}

impl Ast {
    /// The node of the declaration at `i`, unless the walk has nothing to see in it.
    fn decl_node(&self, i: u32) -> Option<AstNode> {
        match self.decls[i as usize] {
            Decl::Field(_) | Decl::Let { .. } => Some(AstNode::Decl(i)),
            Decl::Embed(_) => Some(AstNode::Embed(i)),
            Decl::Comprehension(e) => Some(AstNode::Expr(e)),
            Decl::Ellipsis(_) | Decl::Attribute(_) | Decl::Bad(_) => None,
        }
    }

    /// The children of an expression.
    fn expr_children(&self, e: ExprId, out: &mut Vec<AstNode>) {
        let ex = AstNode::Expr;
        match self[e].kind {
            ExprKind::Interpolation { exprs, .. } => {
                out.extend(self[exprs].iter().map(|&x| ex(x)));
            }
            ExprKind::Struct { decls, .. } => {
                out.extend(ids(decls).filter_map(|i| self.decl_node(i)));
            }
            ExprKind::List { elems, .. } => out.extend(self[elems].iter().map(|&x| ex(x))),
            ExprKind::Comprehension(c) => {
                out.extend(ids(c.clauses).map(AstNode::Clause));
                out.push(ex(c.value));
                out.extend(c.fallback.map(ex));
            }
            ExprKind::Ellipsis(x) => out.extend(x.map(ex)),
            ExprKind::Paren(x)
            | ExprKind::Optional(x)
            | ExprKind::Open(x)
            | ExprKind::Unary { x, .. } => out.push(ex(x)),
            ExprKind::Selector { x, sel, .. } => out.extend([ex(x), ident(sel)]),
            ExprKind::Index { x, index } => out.extend([ex(x), ex(index)]),
            ExprKind::Slice { x, lo, hi } => {
                out.push(ex(x));
                out.extend(lo.map(ex));
                out.extend(hi.map(ex));
            }
            ExprKind::Call { func, args, .. } => {
                out.push(ex(func));
                for a in &self[args] {
                    out.extend(a.label.map(ident));
                    out.push(ex(a.value));
                }
            }
            ExprKind::Binary { x, y, .. } => out.extend([ex(x), ex(y)]),
            ExprKind::Alias { ident: id, expr } => out.extend([ident(id), ex(expr)]),
            ExprKind::Func(f) => {
                out.extend(ids(f.params).map(AstNode::Param));
                out.extend(f.ret.map(ex));
                out.extend(f.body.map(ex));
            }
            _ => {}
        }
    }

    /// What the scope walk sees of an expression.
    fn expr_view(&self, e: ExprId) -> View<AstNode> {
        match self[e].kind {
            ExprKind::Struct { decls, .. } => {
                View::Scope(ids(decls).filter_map(|i| self.decl_node(i)).collect())
            }
            ExprKind::List { elems, .. } => {
                View::List(self[elems].iter().map(|&x| AstNode::Expr(x)).collect())
            }
            ExprKind::Comprehension(c) => View::Comprehension {
                clauses: ids(c.clauses).map(AstNode::Clause).collect(),
                value: AstNode::Expr(c.value),
                fallback: c.fallback.map(AstNode::Expr),
            },
            ExprKind::Paren(_) => View::Paren,
            ExprKind::Interpolation { .. } => View::Interpolation,
            ExprKind::Selector { x, .. } => View::Selector(AstNode::Expr(x)),
            ExprKind::Ident(_) => View::Ident,
            ExprKind::Alias { ident: id, expr } => View::Alias {
                ident: ident(id),
                expr: AstNode::Expr(expr),
            },
            ExprKind::Func(f) => View::Func {
                params: ids(f.params).map(AstNode::Param).collect(),
                ret: f.ret.map(AstNode::Expr),
                body: f.body.map(AstNode::Expr),
            },
            _ => View::Other,
        }
    }

    /// The label of the field at `i`, without its alias `X=`.
    fn bare_label(&self, i: u32) -> AstNode {
        let Decl::Field(f) = self.decls[i as usize] else {
            return AstNode::BadLabel(i);
        };
        match f.label {
            Label::Ident(id) => ident(id),
            Label::String(e) => AstNode::Expr(e),
            Label::Dynamic(_) => AstNode::Dynamic(i),
            Label::Pattern(_) => AstNode::Pattern(i),
            Label::Bad(_) => AstNode::BadLabel(i),
        }
    }

    /// The label of the field at `i`, with its alias `X=`.
    fn field_label(&self, i: u32) -> AstNode {
        match self.decls[i as usize] {
            Decl::Field(Field { alias: Some(_), .. }) => AstNode::LabelAlias(i),
            _ => self.bare_label(i),
        }
    }

    /// The offset Go reports an error at `n` at.
    pub fn scope_pos(&self, n: AstNode) -> u32 {
        match n {
            AstNode::File | AstNode::Imports => 0,
            AstNode::Import(i) => self.imports[i as usize].span.start,
            AstNode::Decl(i)
            | AstNode::Embed(i)
            | AstNode::LabelAlias(i)
            | AstNode::Dynamic(i)
            | AstNode::Pattern(i)
            | AstNode::BadLabel(i) => match self.decls[i as usize] {
                Decl::Field(f) => f.span.start,
                Decl::Let { span, .. } => span.start,
                Decl::Embed(e) => self[e].span.start,
                _ => 0,
            },
            AstNode::Expr(e) => self[e].span.start,
            AstNode::Ident(_, start) => start,
            AstNode::Postfix(i) => match self.decls[i as usize] {
                Decl::Field(Field {
                    postfix_alias: Some(a),
                    ..
                }) => a.span.start,
                _ => 0,
            },
            AstNode::ParamPostfix(i) => self.params[i as usize].alias.map_or(0, |a| a.span.start),
            AstNode::Clause(i) => match self.clauses[i as usize] {
                Clause::For { span, .. }
                | Clause::If { span, .. }
                | Clause::Let { span, .. }
                | Clause::Try { span, .. } => span.start,
            },
            AstNode::Param(i) => {
                let p = self.params[i as usize];
                p.label
                    .map(|l| l.span.start)
                    .or(p.alias.map(|a| a.span.start))
                    .unwrap_or(self[p.value].span.start)
            }
        }
    }
}

struct NoHooks;

impl Hooks<AstScope<'_>> for NoHooks {
    fn ident(&mut self, _w: &mut Walker<'_, AstScope<'_>>, _s: ScopeId, _n: AstNode) -> bool {
        false
    }
}

/// The errors Go's `astutil.Resolve` reports for a parsed file, at their offsets, in the
/// order it reports them.
pub fn resolve_errors(ast: &Ast, src: &str) -> Vec<(u32, String)> {
    let mut t = AstScope { ast, src };
    let mut w = Walker::new(&mut t);
    let s = w.root();
    w.walk(&mut NoHooks, AstNode::File, s);
    w.errs
        .into_iter()
        .map(|(n, msg)| (ast.scope_pos(n), msg))
        .collect()
}

/// Go's `strconv.Unquote` for the double-quoted single-line strings an import path or a
/// label may be.
pub fn go_unquote(lit: &str) -> Option<String> {
    if !lit.starts_with('"') || lit.starts_with("\"\"\"") {
        return None;
    }
    crate::literal::unquote(lit).ok()?.into_string().ok()
}

/// The identifier an import path binds without a name (Go's `ImportPath.Qualifier`), or
/// empty if it binds none.
pub fn import_qualifier(p: &str) -> String {
    if let Some(i) = p.rfind(['/', ':'])
        && p.as_bytes()[i] == b':'
    {
        return p[i + 1..].to_owned();
    }
    let path = match p.split_once('@') {
        Some((path, v)) if !v.is_empty() => path,
        _ => p,
    };
    let q = path.rsplit_once('/').map_or(path, |(_, q)| q);
    if !is_valid_ident(q) || q.starts_with('#') || q == "_" {
        return String::new();
    }
    q.to_owned()
}
