//! The vertices a value's conjuncts reference (Go's `dep.Visit`), statically or, with
//! `Config.Dynamic`, through the evaluated fields of the value (as `tools/flow` uses it).

use std::collections::HashSet;

use crate::ir::{Clause, Comprehension, Decl, ExprId, Ir, ListElem};
use crate::label::Label;
use crate::runtime::Runtime;
use crate::store::{ConjExpr, EnvId, VertexId};

/// A dependency found by [`Runtime::visit_dependencies`] (Go's `dep.Dependency`).
#[derive(Clone, Copy, Debug)]
pub struct Dependency {
    /// The referenced value.
    pub node: VertexId,
    /// The reference that resolved to the node (Go's `Reference`): with a reference chain
    /// looked through, the outermost reference of the chain.
    pub(crate) reference: ExprId,
    /// The reference was found in the conjuncts of the visited value itself, not in one of
    /// its fields or in a value reached by recursing (Go's `IsRoot`).
    pub is_root: bool,
    /// The reference points into an imported package (Go's `Import() != nil`).
    pub import: bool,
    /// That package, by index.
    pub(crate) pkg: Option<usize>,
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
    /// Go's `recurse`: also process the references unified into other fields
    /// (`Config.Descend`).
    recurse: bool,
    /// Go's `all`: like `recurse`, but temporarily overridden for special cases.
    all: bool,
    /// Go's `top`.
    top: bool,
    /// Go's `topRef`: the outermost reference of the chain being resolved.
    top_ref: Option<ExprId>,
    /// Go's `pathStack`: the selectors and indices whose operands are being looked into.
    path_stack: Vec<(EnvId, ExprId)>,
    /// Go's `numRefs`: the dependencies reported so far.
    num_refs: usize,
    /// Go's `cfgDynamic`.
    dynamic: bool,
    /// References already resolved (Go's `resolved`).
    resolved: HashSet<(EnvId, ExprId)>,
    /// Resolvers whose detached target was looked into (Go's `visitedInternal`).
    visited_internal: HashSet<ExprId>,
    /// The vertex of the scopes of literals and comprehensions (Go's `empty`): names
    /// declared in them resolve to nothing, so they are not dependencies.
    empty: VertexId,
    out: Vec<VertexId>,
    /// Inside a reference into an imported package (Go's `pkg`), by index.
    import: Option<usize>,
    /// Dynamic mode (Go's `Config.Dynamic`): the expressions whose fields are visited.
    marked: Option<HashSet<ExprId>>,
    cb: Option<&'a mut dyn DependencyVisitor>,
}

impl Runtime {
    fn new_visit<'a>(&mut self, node: VertexId, descend: bool, dynamic: bool) -> Visit<'a> {
        let empty = self.eng.store.new_vertex(Label::index(0), None);
        Visit {
            node,
            recurse: descend,
            all: descend,
            top: true,
            top_ref: None,
            path_stack: Vec::new(),
            num_refs: 0,
            dynamic,
            resolved: HashSet::new(),
            visited_internal: HashSet::new(),
            empty,
            out: Vec::new(),
            import: None,
            marked: None,
            cb: None,
        }
    }

    /// The vertices the conjuncts of `v` reference, in order (Go's `dep.Visit` with no
    /// config: each `Dependency.Node`). References within the fields of struct and list
    /// literals are not followed, except in call arguments; references local to a literal
    /// or comprehension are not dependencies; values computed in place are looked through.
    pub fn dependencies(&mut self, v: VertexId) -> Vec<VertexId> {
        let node = self.eng.store.deref(v);
        let mut s = self.new_visit(node, false, false);
        self.mark_conjuncts(v, &mut s);
        s.out
    }

    /// Go's `dep.Visit` with `Config{Dynamic: true}`: the dependencies of `v` and of the
    /// fields of `v` that its own conjuncts declare, reported to `f` in order.
    pub fn visit_dependencies(&mut self, v: VertexId, f: &mut dyn DependencyVisitor) {
        let mut s = self.new_visit(v, false, true);
        s.cb = Some(f);
        self.visit_dynamic(v, true, &mut s);
    }

    /// Go's `dep.Visit` with `Config{Descend: true}`, as the self-contained exporter uses
    /// it: the dependencies of `v` and of all values within it, reported to `f`.
    pub(crate) fn visit_descend(&mut self, v: VertexId, f: &mut dyn DependencyVisitor) {
        let mut s = self.new_visit(v, true, false);
        s.cb = Some(f);
        self.visit(v, true, &mut s);
    }

    /// Go's `visitor.visit`.
    fn visit(&mut self, n: VertexId, top: bool, s: &mut Visit<'_>) {
        let (saved_node, saved_top) = (s.node, s.top);
        s.node = n;
        s.top = top;
        self.mark_conjuncts(n, s);
        s.node = saved_node;
        s.top = saved_top;
    }

    /// Go's `visitReusingVisitor` in dynamic mode.
    fn visit_dynamic(&mut self, n: VertexId, top: bool, s: &mut Visit<'_>) {
        let mut marked = s.marked.take().unwrap_or_default();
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
        self.visit(n, top, s);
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

    /// The package reference `e` is rooted at, if an import (Go's `importRef`).
    fn import_ref(&self, e: ExprId) -> Option<usize> {
        match self.eng.prog.ir(e) {
            Ir::Import(p) => Some(p.0 as usize),
            Ir::Selector { x, .. } | Ir::Index { x, .. } => self.import_ref(*x),
            _ => None,
        }
    }

    /// Go's `markConjuncts`.
    fn mark_conjuncts(&mut self, v: VertexId, s: &mut Visit<'_>) {
        for c in self.eng.store.v(v).conjuncts.clone() {
            if let ConjExpr::Expr(e) = c.expr {
                self.mark_expr(e, c.env, s);
            }
        }
    }

    /// A scope of a literal or comprehension (Go's `Environment{Vertex: empty}`).
    fn local_env(&mut self, env: EnvId, s: &Visit<'_>) -> EnvId {
        self.eng.new_env(Some(env), s.empty)
    }

    /// Whether `e` is a reference (Go's `adt.Resolver`).
    fn is_resolver(&self, e: ExprId) -> bool {
        matches!(
            self.eng.prog.ir(e),
            Ir::FieldRef { .. }
                | Ir::ValueRef { .. }
                | Ir::LetRef { .. }
                | Ir::Import(_)
                | Ir::Selector { .. }
                | Ir::Index { .. }
        )
    }

    /// Go's `markExpr`.
    fn mark_expr(&mut self, e: ExprId, env: EnvId, s: &mut Visit<'_>) {
        if self.is_resolver(e) {
            self.mark_resolver(env, e, s);
            return;
        }
        let saved = s.top_ref.take();
        self.mark_non_resolver(e, env, s);
        s.top_ref = saved;
    }

    fn mark_non_resolver(&mut self, e: ExprId, env: EnvId, s: &mut Visit<'_>) {
        match self.eng.prog.ir(e).clone() {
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
                let env = self.local_env(env, s);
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
                let env = self.local_env(env, s);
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

    /// Go's `markResolver`.
    fn mark_resolver(&mut self, env: EnvId, e: ExprId, s: &mut Visit<'_>) {
        if !s.resolved.insert((env, e)) {
            return;
        }
        if let Ok(Some(w)) = self.eng.resolve(e, env) {
            let arc = self.arc_of(e, env, w);
            self.report(env, e, arc, s);
            return;
        }
        // An unresolved reference: its parts may resolve on their own.
        match self.eng.prog.ir(e).clone() {
            Ir::Index { x, index } => {
                self.mark_expr(x, env, s);
                self.mark_expr(index, env, s);
            }
            Ir::Selector { x, .. } => self.mark_expr(x, env, s),
            Ir::LetRef { up, id } => {
                let env = self.eng.env_up(env, up);
                let x = self.eng.prog.let_expr(id);
                self.mark_expr(x, env, s);
            }
            _ => {}
        }
    }

    /// Go's `markSubExpr`.
    fn mark_sub_expr(&mut self, e: ExprId, env: EnvId, s: &mut Visit<'_>) {
        if s.all {
            let saved = std::mem::replace(&mut s.top, false);
            self.mark_expr(e, env, s);
            s.top = saved;
        }
    }

    /// Go's `markComprehension` with `markClauses`.
    fn mark_comprehension(&mut self, c: &Comprehension, mut env: EnvId, s: &mut Visit<'_>) {
        for cl in &c.clauses {
            match *cl {
                Clause::For { src, .. } => {
                    self.mark_expr(src, env, s);
                    env = self.local_env(env, s);
                }
                Clause::If(x) => self.mark_expr(x, env, s),
                Clause::Let { expr, .. } => {
                    self.mark_expr(expr, env, s);
                    env = self.local_env(env, s);
                }
            }
        }
        self.mark_expr(c.body, env, s);
    }

    /// Go's `reportDependency`: `arc` is what reference `e` resolves to. A value computed in
    /// place or a `let` is looked into: its own references are the dependencies, unless
    /// none is found and `e` is a field reference, or a selection from outside a literal.
    fn report(&mut self, env: EnvId, e: ExprId, arc: VertexId, s: &mut Visit<'_>) {
        let w = self.eng.store.deref(arc);
        if w == s.node || arc == s.empty {
            return;
        }
        let saved_top_ref = s.top_ref;
        if s.top_ref.is_none() && s.path_stack.is_empty() {
            s.top_ref = Some(e);
        }
        self.report_inner(env, e, arc, s);
        s.top_ref = saved_top_ref;
    }

    fn report_inner(&mut self, env: EnvId, e: ExprId, arc: VertexId, s: &mut Visit<'_>) {
        let mut reference = e;
        if !s.recurse
            && s.path_stack.is_empty()
            && let Some(t) = s.top_ref
        {
            reference = t;
        }
        // Go's `IsDetached() || !MayAttach()`: a `let` may not attach.
        let inspect = self.is_detached(arc) || self.eng.let_vertices.contains(&arc);
        if inspect {
            let before = s.num_refs;
            self.mark_internal_resolvers(env, e, arc, s);
            let field_ref = matches!(self.eng.prog.ir(e), Ir::FieldRef { .. });
            if !field_ref && self.is_local(env, e, s) {
                // Rootless nodes are not reported for selectors.
                return;
            }
            if s.num_refs > before {
                // Something the node refers to was reported instead.
                return;
            }
        }
        // Go's `hasLetParent`: a value within a `let` is not reported.
        let mut p = Some(arc);
        while let Some(x) = p {
            if self.eng.let_vertices.contains(&x) {
                return;
            }
            p = self.eng.store.v(x).parent;
        }
        // Expand the path of the selections being looked into.
        let mut v = arc;
        let mut alt = reference;
        for i in (0..s.path_stack.len()).rev() {
            let (xenv, xref) = s.path_stack[i];
            let Some(f) = self.dep_feature(xenv, xref) else {
                break;
            };
            self.eng.expand(v);
            let Some(next) = self.eng.store.arc(self.eng.store.deref(v), f) else {
                break;
            };
            alt = xref;
            if i == 0
                && let Some(t) = s.top_ref
            {
                alt = t;
            }
            v = next;
        }
        if inspect
            && s.path_stack.is_empty()
            && let Some(t) = s.top_ref
        {
            alt = t;
        }
        let saved_import = s.import;
        if let Some(k) = self.import_ref(e) {
            s.import = Some(k);
        }
        s.num_refs += 1;
        self.emit(v, alt, s);
        s.import = saved_import;
    }

    /// Reports dependency `arc` with `reference` to the visitor, recursing if it asks to.
    fn emit(&mut self, arc: VertexId, reference: ExprId, s: &mut Visit<'_>) {
        let w = self.eng.store.deref(arc);
        self.eng.expand(w);
        let Some(cb) = s.cb.take() else {
            s.out.push(w);
            return;
        };
        // The node is the field the reference resolves to, not the value it shares
        // (Go's `Resolve` keeps the indirection of structure sharing in the arc).
        let d = Dependency {
            node: arc,
            reference,
            is_root: s.top,
            import: s.import.is_some(),
            pkg: s.import,
        };
        let recurse = cb.dependency(self, d);
        s.cb = Some(cb);
        if recurse {
            // Go's `Dependency.Recurse`.
            let saved = (s.all, s.top, s.marked.take());
            s.all = s.recurse;
            s.top = true;
            if s.dynamic {
                self.visit_dynamic(w, false, s);
            } else {
                self.visit(w, false, s);
            }
            (s.all, s.top, s.marked) = saved;
            if let Some(cb) = s.cb.take() {
                cb.recursed(self, arc);
                s.cb = Some(cb);
            }
        }
    }

    /// Go's `isLocal`: whether the scope `e` starts from is that of a literal.
    fn is_local(&self, mut env: EnvId, mut e: ExprId, s: &Visit<'_>) -> bool {
        loop {
            match self.eng.prog.ir(e) {
                Ir::FieldRef { up, .. } => {
                    env = self.eng.env_up(env, *up);
                    return self.eng.store.env(env).vertex == s.empty;
                }
                Ir::Selector { x, .. } | Ir::Index { x, .. } if self.is_resolver(*x) => e = *x,
                _ => return self.eng.store.env(env).vertex == s.empty,
            }
        }
    }

    /// Go's `markInternalResolvers`: the references of a node without a path from the root,
    /// and, for a selection, those of the operand, with the selection recorded to expand
    /// what they find.
    fn mark_internal_resolvers(&mut self, env: EnvId, e: ExprId, v: VertexId, s: &mut Visit<'_>) {
        if !s.visited_internal.insert(e) {
            return;
        }
        let saved = s.all;
        if self.eng.let_vertices.contains(&v)
            && let Some(mut m) = s.marked.take()
        {
            for c in &self.eng.store.v(v).conjuncts {
                if let ConjExpr::Expr(x) = c.expr {
                    self.mark_marked(x, &mut m);
                }
            }
            s.marked = Some(m);
        }
        self.mark_conjuncts(v, s);
        s.all = false;
        if let Ir::Selector { x, .. } | Ir::Index { x, .. } = *self.eng.prog.ir(e) {
            self.evaluate_inner(env, x, e, s);
        }
        s.all = saved;
    }

    /// Go's `evaluateInner`: the references of the operand `x` of selection `e`.
    fn evaluate_inner(&mut self, env: EnvId, x: ExprId, e: ExprId, s: &mut Visit<'_>) {
        let crate::value::Value::Vertex(v) = self.eng.eval_expr(x, env) else {
            return;
        };
        self.eng.expand(v);
        s.path_stack.push((env, e));
        self.mark_conjuncts(v, s);
        s.path_stack.pop();
    }

    /// Go's `visitor.feature`: the label selection `e` selects.
    fn dep_feature(&mut self, env: EnvId, e: ExprId) -> Option<Label> {
        match *self.eng.prog.ir(e) {
            Ir::Selector { label, .. } => Some(label),
            Ir::Index { index, .. } => {
                let raw = self.eng.eval_expr(index, env);
                let pos = self.eng.prog.pos(index);
                self.eng.index_label(index, &raw, env, pos).ok()
            }
            _ => None,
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
        if let Some((p, label)) = parent {
            let p = self.eng.store.deref(p);
            let g = self.shared_in_go(p);
            if let Some(a) = self.eng.store.arc(g, label)
                && (g != p || self.eng.store.deref(a) == w)
            {
                return self.deref_non_rooted(a);
            }
        }
        self.field_of(w)
    }

    /// The vertex Go has for `v`: below a vertex that Go structure-shares but that was
    /// unified in here (`Extra::inline_shared`), the arc at the same path of the vertex
    /// shared, as Go's lookups go through sharing.
    fn shared_in_go(&self, v: VertexId) -> VertexId {
        let st = &self.eng.store;
        let mut labels = Vec::new();
        let mut a = v;
        loop {
            if let Some(w) = st.v(a).extra.as_ref().and_then(|x| x.inline_shared) {
                let mut cur = st.deref(w);
                for &l in labels.iter().rev() {
                    let Some(n) = st.arc(cur, l) else {
                        return v;
                    };
                    cur = st.deref(n);
                }
                return cur;
            }
            match st.v(a).parent {
                Some(p) => {
                    labels.push(st.v(a).label);
                    a = p;
                }
                None => return v,
            }
        }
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
