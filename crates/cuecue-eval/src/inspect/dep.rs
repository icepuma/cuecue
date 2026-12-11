//! The vertices a value's conjuncts reference (Go's `dep.Visit`), statically or, with
//! `Config.Dynamic`, through the evaluated fields of the value (as `tools/flow` uses it).

use std::collections::HashSet;

use crate::ir::{Clause, Comprehension, Decl, ExprId, Ir, LetId, ListElem};
use crate::label::Label;
use crate::runtime::Runtime;
use crate::store::{ConjExpr, EnvId, VertexId};

/// A dependency found by [`Runtime::visit_dependencies`] (Go's `dep.Dependency`).
#[derive(Clone, Copy, Debug)]
pub struct Dependency {
    /// The referenced value.
    pub node: VertexId,
    /// The reference was found in the conjuncts of the visited value itself, not in one of
    /// its fields or in a value reached by recursing (Go's `IsRoot`).
    pub is_root: bool,
    /// The reference points into an imported package (Go's `Import() != nil`).
    pub import: bool,
}

/// Receives the dependencies of [`Runtime::visit_dependencies`].
pub trait DependencyVisitor {
    /// Called for each dependency. Returning `true` visits the dependencies of
    /// `d.node` too, as Go's `Dependency.Recurse` does, after which
    /// [`DependencyVisitor::recursed`] is called.
    fn dependency(&mut self, rt: &mut Runtime, d: Dependency) -> bool;

    /// Called after recursing into `node`.
    fn recursed(&mut self, rt: &mut Runtime, node: VertexId);
}

/// The state of one walk (Go's `dep.visitor`).
struct Visit<'a> {
    /// The value whose dependencies are collected: references to it are not reported.
    node: VertexId,
    /// Inside call arguments (Go's `all`): the fields of struct and list literals count too.
    all: bool,
    /// The `let`s and detached vertices already walked (Go's `visitedInternal`).
    lets: HashSet<(EnvId, LetId)>,
    internal: HashSet<VertexId>,
    /// References already resolved (Go's `resolved`).
    resolved: HashSet<(EnvId, ExprId)>,
    out: Vec<VertexId>,
    /// Go's `top`.
    top: bool,
    /// Inside a reference into an imported package (Go's `pkg`).
    import: bool,
    /// Dynamic mode (Go's `Config.Dynamic`): the expressions whose fields are visited.
    marked: Option<HashSet<ExprId>>,
    cb: Option<&'a mut dyn DependencyVisitor>,
}

impl Visit<'_> {
    fn new(node: VertexId) -> Self {
        Visit {
            node,
            all: false,
            lets: HashSet::new(),
            internal: HashSet::new(),
            resolved: HashSet::new(),
            out: Vec::new(),
            top: true,
            import: false,
            marked: None,
            cb: None,
        }
    }
}

impl Runtime {
    /// The vertices the conjuncts of `v` reference, in order (Go's `dep.Visit` with no
    /// config: each `Dependency.Node`). References within the fields of struct and list
    /// literals are not followed, except in call arguments; references local to a literal
    /// or comprehension are not dependencies; `let`s are looked through.
    pub fn dependencies(&mut self, v: VertexId) -> Vec<VertexId> {
        let node = self.eng.store.deref(v);
        let mut s = Visit::new(node);
        self.mark_conjuncts(v, &mut s);
        s.out
    }

    /// Go's `dep.Visit` with `Config{Dynamic: true}`: the dependencies of `v` and of the
    /// fields of `v` that its own conjuncts declare, reported to `f` in order.
    pub fn visit_dependencies(&mut self, v: VertexId, f: &mut dyn DependencyVisitor) {
        let mut s = Visit::new(v);
        s.cb = Some(f);
        self.visit_dynamic(v, true, &mut s);
    }

    /// Go's `visitReusingVisitor` in dynamic mode.
    fn visit_dynamic(&mut self, n: VertexId, top: bool, s: &mut Visit<'_>) {
        let mut marked = HashSet::new();
        for c in &self.eng.store.v(n).conjuncts {
            if let ConjExpr::Expr(e) = c.expr {
                self.mark_marked(e, &mut marked);
            }
        }
        s.marked = Some(marked);
        self.dynamic(n, top, s);
    }

    /// Go's `visitor.dynamic`: visits `n` if one of its conjuncts was marked, then its
    /// regular fields.
    fn dynamic(&mut self, n: VertexId, top: bool, s: &mut Visit<'_>) {
        let found = self.eng.store.v(n).conjuncts.iter().any(|c| match c.expr {
            ConjExpr::Expr(e) => s.marked.as_ref().is_some_and(|m| m.contains(&e)),
            ConjExpr::Value(_) => false,
        });
        if !found {
            return;
        }
        let (saved_node, saved_top) = (s.node, s.top);
        s.node = n;
        s.top = top;
        self.mark_conjuncts(n, s);
        s.node = saved_node;
        s.top = saved_top;
        self.eng.expand(n);
        let n = self.eng.store.deref(n);
        for a in self.eng.store.v(n).arcs.clone() {
            self.eng.expand(a);
            if self.eng.store.v(a).arc_type != crate::ir::ArcType::Member {
                continue;
            }
            self.dynamic(a, false, s);
        }
    }

    /// Go's `marked.markExpr`: the expressions whose values become fields of the value.
    fn mark_marked(&self, e: ExprId, m: &mut HashSet<ExprId>) {
        m.insert(e);
        match self.eng.prog.ir(e) {
            Ir::Unify(x, y) => {
                let (x, y) = (*x, *y);
                self.mark_marked(x, m);
                self.mark_marked(y, m);
            }
            Ir::Open(x) => self.mark_marked(*x, m),
            Ir::Struct(sid) => {
                for d in &self.eng.prog.strukt(*sid).decls {
                    match d {
                        Decl::Field { value, .. }
                        | Decl::Pattern { value, .. }
                        | Decl::Dynamic { value, .. }
                        | Decl::Embed(value) => self.mark_marked(*value, m),
                        Decl::Comprehension(c) => self.mark_marked_comprehension(c, m),
                        Decl::Ellipsis => {}
                    }
                }
            }
            Ir::List { elems, rest } => {
                for el in elems {
                    match el {
                        ListElem::Expr(x) => self.mark_marked(*x, m),
                        ListElem::Comprehension(c) => self.mark_marked_comprehension(c, m),
                    }
                }
                if let Some(Some(x)) = rest {
                    self.mark_marked(*x, m);
                }
            }
            Ir::Disjunction { elems, .. } => {
                for (x, _) in elems {
                    self.mark_marked(*x, m);
                }
            }
            _ => {}
        }
    }

    fn mark_marked_comprehension(&self, c: &Comprehension, m: &mut HashSet<ExprId>) {
        for cl in &c.clauses {
            match cl {
                Clause::For { src: x, .. } | Clause::If(x) | Clause::Let { expr: x, .. } => {
                    self.mark_marked(*x, m);
                }
            }
        }
        self.mark_marked(c.body, m);
    }

    /// Whether reference `e` is rooted at an import (Go's `importRef`).
    fn is_import_ref(&self, e: ExprId) -> bool {
        match self.eng.prog.ir(e) {
            Ir::Import(_) => true,
            Ir::Selector { x, .. } | Ir::Index { x, .. } => self.is_import_ref(*x),
            _ => false,
        }
    }

    fn mark_conjuncts(&mut self, v: VertexId, s: &mut Visit<'_>) {
        for c in self.eng.store.v(v).conjuncts.clone() {
            if let ConjExpr::Expr(e) = c.expr {
                self.mark_expr(e, c.env, s);
            }
        }
    }

    /// A scope of a literal or comprehension (Go's `Environment{Vertex: empty}`): names
    /// declared in it resolve to nothing, so they are not dependencies.
    fn local_env(&mut self, env: EnvId) -> EnvId {
        let empty = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.new_env(Some(env), empty)
    }

    fn mark_expr(&mut self, e: ExprId, env: EnvId, s: &mut Visit<'_>) {
        match self.eng.prog.ir(e).clone() {
            Ir::LetRef { up, id } => {
                // Go: a let's vertex has a let parent and is only looked through.
                let env = self.eng.env_up(env, up);
                if s.lets.insert((env, id)) {
                    let x = self.eng.prog.let_expr(id);
                    self.mark_expr(x, env, s);
                }
            }
            Ir::FieldRef { .. }
            | Ir::ValueRef { .. }
            | Ir::Import(_)
            | Ir::Selector { .. }
            | Ir::Index { .. } => match self.resolve_dep(e, env, s) {
                None => {}
                Some(Ok(Some(w))) => {
                    let saved = s.import;
                    s.import |= self.is_import_ref(e);
                    self.report(w, s);
                    s.import = saved;
                }
                _ => match self.eng.prog.ir(e).clone() {
                    Ir::Selector { x, .. } => self.mark_expr(x, env, s),
                    Ir::Index { x, index } => {
                        self.mark_expr(x, env, s);
                        self.mark_expr(index, env, s);
                    }
                    _ => {}
                },
            },
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) => {
                self.mark_expr(x, env, s);
                self.mark_expr(y, env, s);
            }
            Ir::Unary { x, .. } | Ir::Bound { x, .. } | Ir::Open(x) => self.mark_expr(x, env, s),
            Ir::Outer { up, x } => {
                let env = self.eng.env_up(env, up);
                self.mark_expr(x, env, s);
            }
            Ir::Interpolation { exprs, .. } => {
                for x in exprs {
                    self.mark_expr(x, env, s);
                }
            }
            Ir::Call { func, args, .. } => {
                self.mark_expr(func, env, s);
                let saved = std::mem::replace(&mut s.all, true);
                for a in args {
                    self.mark_expr(a, env, s);
                }
                s.all = saved;
            }
            Ir::Disjunction { elems, .. } => {
                for (x, _) in elems {
                    self.mark_expr(x, env, s);
                }
            }
            Ir::Slice { x, lo, hi } => {
                for x in [Some(x), lo, hi].into_iter().flatten() {
                    self.mark_expr(x, env, s);
                }
            }
            Ir::List { elems, rest } => {
                let env = self.local_env(env);
                for el in elems {
                    match el {
                        ListElem::Comprehension(c) => self.mark_comprehension(&c, env, s),
                        ListElem::Expr(x) => self.mark_sub_expr(x, env, s),
                    }
                }
                if let Some(Some(x)) = rest {
                    self.mark_sub_expr(x, env, s);
                }
            }
            Ir::Struct(sid) => {
                let env = self.local_env(env);
                for d in self.eng.prog.strukt(sid).decls.clone() {
                    match d {
                        Decl::Field { value, .. } => self.mark_sub_expr(value, env, s),
                        Decl::Pattern { filter, value, .. } => {
                            self.mark_expr(filter, env, s);
                            self.mark_sub_expr(value, env, s);
                        }
                        Decl::Dynamic { key, value, .. } => {
                            self.mark_expr(key, env, s);
                            self.mark_sub_expr(value, env, s);
                        }
                        Decl::Comprehension(c) => self.mark_comprehension(&c, env, s),
                        Decl::Embed(x) => self.mark_expr(x, env, s),
                        Decl::Ellipsis => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn mark_sub_expr(&mut self, e: ExprId, env: EnvId, s: &mut Visit<'_>) {
        if s.all {
            self.mark_expr(e, env, s);
        }
    }

    fn mark_comprehension(&mut self, c: &Comprehension, mut env: EnvId, s: &mut Visit<'_>) {
        for cl in &c.clauses {
            match *cl {
                Clause::For { src, .. } => {
                    self.mark_expr(src, env, s);
                    env = self.local_env(env);
                }
                Clause::If(x) => self.mark_expr(x, env, s),
                Clause::Let { expr, .. } => {
                    self.mark_expr(expr, env, s);
                    env = self.local_env(env);
                }
            }
        }
        self.mark_expr(c.body, env, s);
    }

    /// Go's `reportDependency`: a detached vertex (a value computed in place, not a field)
    /// is looked through; its own references are the dependencies.
    fn report(&mut self, arc: VertexId, s: &mut Visit<'_>) {
        let w = self.eng.store.deref(arc);
        if w == s.node {
            return;
        }
        let x = self.eng.store.v(w);
        let detached = x.parent.is_none() && !self.eng.pkgs.iter().any(|p| p.root == Some(w));
        if detached {
            if s.internal.insert(w) {
                let saved = std::mem::replace(&mut s.all, false);
                self.mark_conjuncts(w, s);
                s.all = saved;
            }
            return;
        }
        // Go's `hasLetParent`: a value within a `let` is not reported.
        let mut p = Some(arc);
        while let Some(x) = p {
            if self.eng.let_vertices.contains(&x) {
                return;
            }
            p = self.eng.store.v(x).parent;
        }
        self.eng.expand(w);
        let Some(cb) = s.cb.take() else {
            s.out.push(w);
            return;
        };
        // The node is the field the reference resolves to, not the value it shares
        // (Go's `Resolve` keeps the indirection of structure sharing in the arc).
        let d = Dependency {
            node: arc,
            is_root: s.top,
            import: s.import,
        };
        let recurse = cb.dependency(self, d);
        if recurse {
            // Go's `Dependency.Recurse`.
            let saved = (s.all, s.top, s.marked.take(), s.node);
            s.all = false;
            s.top = true;
            s.cb = Some(cb);
            self.visit_dynamic(w, false, s);
            let cb = s.cb.take();
            (s.all, s.top, s.marked, s.node) = saved;
            if let Some(cb) = cb {
                cb.recursed(self, arc);
                s.cb = Some(cb);
            }
        } else {
            s.cb = Some(cb);
        }
    }

    /// Go's `Vertex.IsDetached`: no vertex on the way up to the top is rooted, as only
    /// the arcs below a package root are. A value computed in place is not an arc of its
    /// parent.
    pub(crate) fn is_detached(&self, mut v: VertexId) -> bool {
        let st = &self.eng.store;
        if st.v(v).parent.is_none() {
            return !self.eng.pkgs.iter().any(|p| p.root == Some(v));
        }
        // Up through the arcs: a value computed in place has a parent it is no arc of.
        while let Some(p) = st.v(v).parent {
            if !st.v(st.deref(p)).arcs.contains(&v) {
                return true;
            }
            v = p;
        }
        false
    }

    /// Resolves reference `e` once per environment (Go's `resolved`): `None` when it was
    /// already resolved.
    fn resolve_dep(
        &mut self,
        e: ExprId,
        env: EnvId,
        s: &mut Visit<'_>,
    ) -> Option<crate::error::EvalResult<Option<VertexId>>> {
        if !s.resolved.insert((env, e)) {
            return None;
        }
        Some(
            self.eng
                .resolve(e, env)
                .map(|w| w.map(|w| self.arc_of(e, env, w))),
        )
    }

    /// The field reference `e` selects, whose value is `w` (Go's `Resolve` returns the
    /// field; lookups return the value it shares, which may be another field's, such as a
    /// package member for `env: os.Environ`).
    fn arc_of(&mut self, e: ExprId, env: EnvId, w: VertexId) -> VertexId {
        let parent = match self.eng.prog.ir(e).clone() {
            Ir::FieldRef { up, label } => {
                let env = self.eng.env_up(env, up);
                Some((self.eng.store.env(env).vertex, label))
            }
            Ir::Selector { x, label } => match self.eng.resolve(x, env) {
                Ok(Some(p)) => Some((p, label)),
                _ => None,
            },
            _ => None,
        };
        if let Some((p, label)) = parent
            && let Some(a) = self.eng.store.arc(self.eng.store.deref(p), label)
            && self.eng.store.deref(a) == w
        {
            return self.deref_non_rooted(a);
        }
        self.field_of(w)
    }

    /// Go's `Vertex.DerefNonRooted`, which `OpContext.Resolve` applies: indirections that
    /// are not structure sharing (a `for` value binding) are followed to the vertex they
    /// stand for.
    fn deref_non_rooted(&self, mut v: VertexId) -> VertexId {
        let st = &self.eng.store;
        while let Some(f) = st.v(v).forward
            && !st.v(f).is_disjunct
            && !st.v(v).shared
        {
            v = f;
        }
        v
    }

    /// The field whose value `w` is: lookups return the value a field shares, such as
    /// the default of a disjunction kept below it, where Go's `Resolve` returns the field.
    fn field_of(&self, w: VertexId) -> VertexId {
        let mut a = w;
        while let Some(p) = self.eng.store.v(a).parent
            && self.eng.store.deref(p) == a
        {
            a = p;
        }
        a
    }
}
