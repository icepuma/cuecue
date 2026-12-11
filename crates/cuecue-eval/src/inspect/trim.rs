//! Conjunct-level introspection for `cue trim`: what Go's `tools/trim/trimv3.go` reads from
//! `adt` (leaf conjuncts with their sources, struct literals, pattern constraints,
//! disjunction branches, the vertices references resolve to) and its `equallySpecific`
//! subsumption test.

use crate::ir::{Clause, Comprehension, Decl, ExprId, Ir, ListElem, Pos};
use crate::label::Label;
use crate::runtime::Runtime;
use crate::store::{ConjExpr, Conjunct as Conj, EnvId, Status, VertexId};

/// The kind of syntax node a [`Src`] points at, which tells nodes starting at the same
/// offset apart. Where nested nodes share both (`a.b.c`, `a & b & c`), it is the outermost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SrcKind {
    /// A field, pattern constraint or dynamic field: the offset of its label.
    Field,
    /// A `let` declaration of a struct: the offset of `let`.
    Let,
    /// An identifier: a reference, `_` or a basic type (`int`).
    Ident,
    Selector,
    Index,
    Slice,
    Call,
    /// A unary expression, bounds included (`>0`).
    Unary,
    /// A binary expression, `&` and `|` included.
    Binary,
    StructLit,
    ListLit,
    /// A basic literal: number, string, bytes, `true`, `false`, `null`.
    Literal,
    Interpolation,
    /// A comprehension: the offset of its body struct.
    Comprehension,
    Other,
}

/// Where a conjunct or expression was written: a file index (see the facade for paths), the
/// start offset and the node kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Src {
    pub file: u32,
    pub offset: u32,
    pub kind: SrcKind,
}

impl Src {
    fn at(pos: Pos, kind: SrcKind) -> Option<Src> {
        (pos != Pos::NONE).then_some(Src {
            file: pos.file,
            offset: pos.offset,
            kind,
        })
    }
}

/// A conjunct of a vertex (Go's `adt.Conjunct`), for [`Runtime::equally_specific`] and the
/// other conjunct-level queries.
#[derive(Clone, Debug)]
pub struct Conjunct {
    /// The vertex it is a conjunct of.
    owner: VertexId,
    c: Conj,
}

/// A leaf conjunct of a vertex with its sources.
#[derive(Clone, Debug)]
pub struct ConjunctInfo {
    pub conjunct: Conjunct,
    /// The declaration holding it (Go's `c.Field().Source()`): a field, or the expression
    /// itself when embedded. `None` for values not written in a source.
    pub field: Option<Src>,
    /// Its expression (Go's `c.Expr().Source()`).
    pub expr: Option<Src>,
    /// The number of default branches when the expression is a disjunction with defaults
    /// (Go's `DisjunctionExpr.HasDefaults`).
    pub default_branches: usize,
}

impl Runtime {
    fn src_kind(&self, e: ExprId) -> SrcKind {
        match self.eng.prog.ir(e) {
            Ir::Top
            | Ir::Basic(_)
            | Ir::FieldRef { .. }
            | Ir::LabelRef { .. }
            | Ir::ValueRef { .. }
            | Ir::Outer { .. }
            | Ir::SelfRef
            | Ir::LetRef { .. }
            | Ir::Import(_)
            | Ir::Builtin(_) => SrcKind::Ident,
            Ir::Null | Ir::Bool(_) | Ir::Num(_) | Ir::Str(_) | Ir::Bytes(_) => SrcKind::Literal,
            Ir::Interpolation { .. } => SrcKind::Interpolation,
            Ir::Struct(_) => SrcKind::StructLit,
            Ir::List { .. } => SrcKind::ListLit,
            Ir::Selector { .. } => SrcKind::Selector,
            Ir::Index { .. } => SrcKind::Index,
            Ir::Slice { .. } => SrcKind::Slice,
            Ir::Call { .. } => SrcKind::Call,
            Ir::Unary { .. } | Ir::Bound { .. } => SrcKind::Unary,
            Ir::Binary { .. } | Ir::Unify(..) | Ir::Disjunction { .. } => SrcKind::Binary,
            Ir::Bottom(_) | Ir::Open(_) | Ir::Func(_) => SrcKind::Other,
        }
    }

    fn expr_src(&self, e: ExprId) -> Option<Src> {
        Src::at(self.eng.prog.pos(e), self.src_kind(e))
    }

    fn conjunct_info(&self, owner: VertexId, c: &Conj) -> ConjunctInfo {
        let (field, expr, default_branches) = match c.expr {
            ConjExpr::Expr(e) => {
                let prog = &self.eng.prog;
                // The `let` whose expression `e` is.
                let let_pos = || {
                    let i = prog.lets.iter().position(|&x| x == e)?;
                    prog.let_pos.get(i).copied()
                };
                let field = match (prog.label_pos.get(&e), let_pos()) {
                    (Some(&p), _) => Src::at(p, SrcKind::Field),
                    (None, Some(p)) => Src::at(p, SrcKind::Let),
                    (None, None) => self.expr_src(e),
                };
                let defaults = match self.eng.prog.ir(e) {
                    Ir::Disjunction {
                        elems,
                        has_defaults: true,
                    } => elems.iter().filter(|(_, d)| *d).count(),
                    _ => 0,
                };
                (field, self.expr_src(e), defaults)
            }
            ConjExpr::Value(_) => (None, None, 0),
        };
        ConjunctInfo {
            conjunct: Conjunct {
                owner,
                c: c.clone(),
            },
            field,
            expr,
            default_branches,
        }
    }

    /// The conjuncts of `v` as declared (Go's `Vertex.LeafConjuncts`), in order, after
    /// evaluating it.
    pub fn leaf_conjuncts(&mut self, v: VertexId) -> Vec<ConjunctInfo> {
        self.resolved(v);
        if self.is_cleared_disjunct(v) {
            return Vec::new();
        }
        let cs = self.eng.store.v(v).conjuncts.clone();
        cs.iter().map(|c| self.conjunct_info(v, c)).collect()
    }

    /// Whether `v` is one of the values of a disjunction of several: Go's
    /// `finalizeDisjunctions` drops their conjuncts (they would tell more than the value).
    fn is_cleared_disjunct(&self, v: VertexId) -> bool {
        let x = self.eng.store.v(v);
        if !x.is_disjunct {
            return false;
        }
        let Some(p) = x.parent else { return false };
        let px = self.eng.store.v(p);
        px.is_disjunction
            && px
                .disjuncts()
                .iter()
                .any(|d| matches!(d.value, crate::value::Value::Vertex(w) if w == v))
    }

    /// The struct literals unified into `v` (Go's `Vertex.Structs[].StructLit.Src`).
    pub fn struct_sources(&mut self, v: VertexId) -> Vec<Src> {
        self.resolved(v);
        let x = self.eng.store.v(v);
        let lits: Vec<ExprId> = x
            .extra
            .as_ref()
            .map_or_else(Vec::new, |e| e.structs.iter().map(|s| s.lit).collect());
        lits.into_iter().filter_map(|e| self.expr_src(e)).collect()
    }

    /// The arcs of `v` in insertion order after evaluating it (Go's `Vertex.Arcs` once
    /// finalized), fields that do not exist left out, then its `let`s: for each struct
    /// literal unified in, the value each of its `let`s takes there, as references to it
    /// resolve. A vertex sharing another's value has none: see [`Runtime::base_vertex`].
    pub fn evaluated_arcs(&mut self, v: VertexId) -> Vec<VertexId> {
        self.resolved(v);
        let x = self.eng.store.v(v);
        let arcs = x.arcs.clone();
        let structs = x
            .extra
            .as_ref()
            .map_or_else(Vec::new, |e| e.structs.clone());
        let mut out: Vec<VertexId> = arcs
            .into_iter()
            .filter(|&a| self.eng.store.v(a).arc_type != crate::ir::ArcType::NotPresent)
            .collect();
        for r in structs {
            let lets = self.eng.prog.struct_lets(r.sid).to_vec();
            for env in std::iter::once(r.env).chain(r.repeat_envs) {
                for &(_, id) in &lets {
                    out.push(self.eng.let_vertex(env, id));
                }
            }
        }
        out
    }

    /// The vertex whose value `v` takes (Go's `BaseValue.(*Vertex)`): the one it shares
    /// (structure sharing) or the single disjunct it resolved to.
    pub fn base_vertex(&mut self, v: VertexId) -> Option<VertexId> {
        self.resolved(v);
        let f = self.eng.store.v(v).forward?;
        Some(self.rooted_arc(f))
    }

    /// The vertex Go's evaluator has for `v`. Evaluating a vertex again (adding a conjunct
    /// to it once evaluated, as a comprehension yielding into the struct it ranges over does)
    /// replaces its arcs, where Go adds to the same ones: a retired arc, or one below it,
    /// stands for the arc at the same place in the live vertex (a `for` variable bound
    /// before is the rooted arc in Go). A `for` variable is the arc it is bound to.
    fn rooted_arc(&mut self, v: VertexId) -> VertexId {
        let x = self.eng.store.v(v);
        // A `for` value variable is bound to the arc it ranges over.
        if x.conjuncts.is_empty()
            && !x.shared
            && let Some(f) = x.forward
        {
            return self.rooted_arc(f);
        }
        let (label, parent) = (x.label, x.parent);
        let Some(p) = parent else { return v };
        let q = self.rooted_arc(p);
        if q == p && !self.eng.retired.contains(&v) {
            return v;
        }
        self.eng.expand(q);
        self.eng.store.arc(q, label).unwrap_or(v)
    }

    /// `v`, or the disjunct it resolved to (Go's `Vertex.DerefDisjunct`): forwarding is
    /// followed while it leads to a disjunct, not through structure sharing.
    pub fn deref_disjunct(&mut self, mut v: VertexId) -> VertexId {
        self.resolved(v);
        loop {
            let x = self.eng.store.v(v);
            match x.forward {
                Some(f) if !x.shared && self.eng.store.v(f).is_disjunct => v = f,
                _ => return v,
            }
        }
    }

    /// Whether `v` evaluated to a disjunction of several values (Go's
    /// `v.BaseValue.(*adt.Disjunction)`).
    pub fn is_disjunction(&mut self, v: VertexId) -> bool {
        self.resolved(v);
        self.eng.store.v(v).is_disjunction
    }

    /// A vertex outside the tree with `parent` and `label`, holding `cs`, evaluated (Go's
    /// `&adt.Vertex{Parent, Label}` + `InsertConjunct` + `Finalize`).
    fn scratch(&mut self, parent: Option<VertexId>, label: Label, cs: Vec<Conj>) -> VertexId {
        let x = self.eng.store.new_vertex(label, parent);
        let vx = self.eng.store.vm(x);
        vx.arc_type = crate::ir::ArcType::Member;
        vx.conjuncts = cs;
        self.eng.finalize(x);
        x
    }

    /// The pattern constraints of `v` (Go's `PatternConstraints.Pairs[].Constraint`), one
    /// evaluated vertex per distinct pattern holding all its values, in order.
    pub fn pattern_constraints(&mut self, v: VertexId) -> Vec<VertexId> {
        let w = self.resolved(v);
        let ps = self.eng.store.v(w).patterns().to_vec();
        let mut groups: Vec<(VertexId, Vec<Conj>)> = Vec::new();
        for p in ps {
            let f = self.eng.temp_vertex(ConjExpr::Expr(p.filter), p.env);
            self.eng.finalize(f);
            let c = Conj {
                expr: ConjExpr::Expr(p.value),
                env: p.env,
                close: p.close,
            };
            let mut found = false;
            for (g, cs) in &mut groups {
                if self.equals(*g, f) {
                    cs.push(c.clone());
                    found = true;
                    break;
                }
            }
            if !found {
                groups.push((f, vec![c]));
            }
        }
        // Go's `processListLit` turns `[a, ...T]` into the pattern `>=1: T`; equal patterns
        // (the same start) share a constraint.
        let (rest, starts) = self
            .eng
            .store
            .v(w)
            .extra
            .as_ref()
            .map_or_else(Default::default, |e| {
                (e.list_rest.clone(), e.list_rest_start.clone())
            });
        let mut lists: Vec<(u32, Vec<Conj>)> = Vec::new();
        for ((t, env, close), n) in rest.into_iter().zip(starts) {
            let c = Conj {
                expr: ConjExpr::Expr(t),
                env,
                close,
            };
            match lists.iter_mut().find(|(m, _)| *m == n) {
                Some((_, cs)) => cs.push(c),
                None => lists.push((n, vec![c])),
            }
        }
        let label = Label::string(&mut self.eng.int, "*");
        let lists: Vec<VertexId> = lists
            .into_iter()
            .map(|(_, cs)| self.scratch(Some(w), label, cs))
            .collect();
        let mut out: Vec<VertexId> = groups
            .into_iter()
            .map(|(_, cs)| self.scratch(Some(w), label, cs))
            .collect();
        out.extend(lists);
        out
    }

    /// The branches of the disjunctions of `v`, evaluated (Go's `findDisjunctions`): the
    /// disjuncts of its value, then for each conjunct that is a disjunction, each term as a
    /// vertex with the parent and label of `v`.
    pub fn disjunction_branches(&mut self, v: VertexId) -> Vec<VertexId> {
        let w = self.resolved(v);
        let mut out = Vec::new();
        if self.eng.store.v(w).is_disjunction {
            let ds: Vec<_> = self
                .eng
                .store
                .v(w)
                .disjuncts()
                .iter()
                .map(|d| d.value.clone())
                .collect();
            out.extend(ds.into_iter().map(|d| self.eng.value_vertex(d)));
        }
        let (parent, label) = {
            let x = self.eng.store.v(v);
            (x.parent, x.label)
        };
        for c in self.eng.store.v(v).conjuncts.clone() {
            let ConjExpr::Expr(e) = c.expr else { continue };
            let Ir::Disjunction { elems, .. } = self.eng.prog.ir(e).clone() else {
                continue;
            };
            for (x, _) in elems {
                let b = Conj {
                    expr: ConjExpr::Expr(x),
                    ..c.clone()
                };
                out.push(self.scratch(parent, label, vec![b]));
            }
        }
        out
    }

    /// The default branches of a conjunct that is a disjunction with defaults, as conjuncts
    /// in its environment.
    pub fn default_branches(&self, c: &Conjunct) -> Vec<Conjunct> {
        let ConjExpr::Expr(e) = c.c.expr else {
            return Vec::new();
        };
        let Ir::Disjunction { elems, .. } = self.eng.prog.ir(e) else {
            return Vec::new();
        };
        elems
            .iter()
            .filter(|(_, d)| *d)
            .map(|&(x, _)| Conjunct {
                owner: c.owner,
                c: Conj {
                    expr: ConjExpr::Expr(x),
                    ..c.c.clone()
                },
            })
            .collect()
    }

    /// The references in conjunct `c` with the vertices they resolve to (Go's
    /// `resolveElemAll`). Outside function literals, struct and list literals are not
    /// descended into: their fields are arcs with conjuncts of their own. Nothing in a
    /// function literal surfaces that way, so there they are traversed deeply; wherever
    /// compilation adds a scope level (a clause, the body, a nested literal) an empty scope
    /// is pushed.
    pub fn resolved_references(&mut self, c: &Conjunct) -> Vec<(Src, VertexId)> {
        let ConjExpr::Expr(e) = c.c.expr else {
            return Vec::new();
        };
        let mut out = Vec::new();
        self.references_in(vec![(e, c.c.env)], &mut out);
        out
    }

    fn references_in(&mut self, work: Vec<(ExprId, EnvId)>, out: &mut Vec<(Src, VertexId)>) {
        let mut work: Vec<(ExprId, EnvId, bool)> = work
            .into_iter()
            .rev()
            .map(|(e, env)| (e, env, false))
            .collect();
        while let Some((e, env, in_func)) = work.pop() {
            let mut kids = Vec::new();
            // Elements in their own scopes (`(expr, env)`), inside a function literal.
            let mut scoped: Vec<(ExprId, EnvId)> = Vec::new();
            match self.eng.prog.ir(e).clone() {
                Ir::Unary { x, .. } | Ir::Bound { x, .. } | Ir::Open(x) => kids.push(x),
                Ir::Binary { x, y, .. } => kids.extend([x, y]),
                Ir::Unify(x, y) => kids.extend([x, y]),
                Ir::Disjunction { elems, .. } => kids.extend(elems.iter().map(|(x, _)| *x)),
                Ir::Interpolation { exprs, .. } => kids.extend(exprs),
                Ir::Call { func, args, .. } => {
                    kids.push(func);
                    kids.extend(args);
                }
                Ir::Slice { x, lo, hi } => kids.extend([Some(x), lo, hi].into_iter().flatten()),
                // Parameter constraints and defaults and the result type resolve in the
                // literal's closure scope; the body has one more level, the activation.
                Ir::Func(f) => {
                    for p in &f.params {
                        scoped.extend([p.value, p.default].into_iter().flatten().map(|x| (x, env)));
                    }
                    scoped.extend(f.ret.map(|r| (r, env)));
                    if let Some(b) = f.body {
                        let inner = self.push_scope(env);
                        scoped.push((b, inner));
                    }
                }
                Ir::Struct(sid) if in_func => {
                    let senv = self.push_scope(env);
                    for d in self.eng.prog.strukt(sid).decls.clone() {
                        match d {
                            Decl::Field { value, .. } | Decl::Embed(value) => {
                                scoped.push((value, senv));
                            }
                            Decl::Dynamic { key, value, .. }
                            | Decl::Pattern {
                                filter: key, value, ..
                            } => scoped.extend([(key, senv), (value, senv)]),
                            Decl::Ellipsis => {}
                            Decl::Comprehension(c) => self.comprehension_in(&c, senv, &mut scoped),
                        }
                    }
                    for &(_, id) in self.eng.prog.struct_lets(sid) {
                        scoped.push((self.eng.prog.let_expr(id), senv));
                    }
                }
                Ir::List { elems, rest } if in_func => {
                    let lenv = self.push_scope(env);
                    for el in elems {
                        match el {
                            ListElem::Expr(x) => scoped.push((x, lenv)),
                            ListElem::Comprehension(c) => {
                                self.comprehension_in(&c, lenv, &mut scoped);
                            }
                        }
                    }
                    scoped.extend(rest.flatten().map(|x| (x, lenv)));
                }
                // Go converts a label reference to a value reference: the vertex the
                // pattern is applied to.
                Ir::LabelRef { up } => {
                    let fe = self.eng.env_up(env, up);
                    if let Some(s) = self.expr_src(e) {
                        let t = self.rooted_arc(self.eng.store.env(fe).vertex);
                        out.push((s, t));
                    }
                }
                Ir::FieldRef { .. }
                | Ir::ValueRef { .. }
                | Ir::LetRef { .. }
                | Ir::Import(_)
                | Ir::Selector { .. }
                | Ir::Index { .. } => {
                    if let Some(s) = self.expr_src(e)
                        && let Ok(Some(t)) = self.eng.resolve(e, env)
                    {
                        let t = self.rooted_arc(t);
                        out.push((s, t));
                    }
                }
                _ => {}
            }
            // Children in order, depth first (Go's worklist is breadth first, but the
            // order of the results does not matter to trim).
            work.extend(scoped.into_iter().rev().map(|(x, env)| (x, env, true)));
            work.extend(kids.into_iter().rev().map(|x| (x, env, in_func)));
        }
    }

    /// The clauses and body of comprehension `c` in a function literal, each in its scope:
    /// a `for` or `let` clause scopes the clauses after it and the body.
    fn comprehension_in(
        &mut self,
        c: &Comprehension,
        mut env: EnvId,
        out: &mut Vec<(ExprId, EnvId)>,
    ) {
        for cl in &c.clauses {
            match cl {
                Clause::For { src, .. } => {
                    out.push((*src, env));
                    env = self.push_scope(env);
                }
                Clause::Let { expr, .. } => {
                    out.push((*expr, env));
                    env = self.push_scope(env);
                }
                Clause::If(x) => out.push((*x, env)),
            }
        }
        out.push((c.body, env));
    }

    /// A scope below `env` whose names resolve to nothing (Go's `push` of `emptyScope`).
    fn push_scope(&mut self, env: EnvId) -> EnvId {
        let empty = self.empty_scope();
        self.eng.new_env(Some(env), empty)
    }

    /// The comprehensions declared in a struct literal conjunct of `v`, each with the
    /// references its clauses read and the vertices they resolve to, in order (Go's
    /// `linkStructComprehension`). Within the clauses, the names a `for` or `let` binds
    /// resolve to nothing.
    pub fn comprehensions(&mut self, c: &Conjunct) -> Vec<(Src, Vec<(Src, VertexId)>)> {
        let ConjExpr::Expr(e) = c.c.expr else {
            return Vec::new();
        };
        let Ir::Struct(sid) = *self.eng.prog.ir(e) else {
            return Vec::new();
        };
        let decls = self.eng.prog.strukt(sid).decls.clone();
        let child = self.eng.new_env(Some(c.c.env), c.owner);
        let mut out = Vec::new();
        for d in decls {
            let Decl::Comprehension(comp) = d else {
                continue;
            };
            let Some(src) = Src::at(self.eng.prog.pos(comp.body), SrcKind::Comprehension) else {
                continue;
            };
            let mut reads = Vec::new();
            let mut env = child;
            for cl in &comp.clauses {
                let (x, scopes) = match cl {
                    Clause::For { src, .. } => (*src, true),
                    Clause::Let { expr, .. } => (*expr, true),
                    Clause::If(x) => (*x, false),
                };
                self.references_in(vec![(x, env)], &mut reads);
                if scopes {
                    let empty = self.empty_scope();
                    env = self.eng.new_env(Some(env), empty);
                }
            }
            out.push((src, reads));
        }
        out
    }

    /// A finished vertex without arcs: the scope of a clause's bindings, in which their
    /// names resolve to nothing (Go's `emptyScope`).
    fn empty_scope(&mut self) -> VertexId {
        let x = self.eng.store.new_vertex(Label::index(0), None);
        let vx = self.eng.store.vm(x);
        vx.arc_type = crate::ir::ArcType::Member;
        vx.status = Status::Final;
        x
    }

    /// Whether the conjuncts `cs` together are as specific as `v` (Go's trim
    /// `equallySpecific`): a conjunct that is a reference stands for the conjuncts of its
    /// target; the result is evaluated with the parent and label of `v`, must close a list
    /// `v` closes, and must be subsumed with defaults taken on both sides (Go's
    /// `subsume.Profile{Defaults: true, LeftDefault: true}`).
    pub fn equally_specific(&mut self, v: VertexId, cs: &[Conjunct]) -> bool {
        let mut conj = Vec::new();
        for c in cs {
            if let ConjExpr::Expr(e) = c.c.expr
                && matches!(
                    self.eng.prog.ir(e),
                    Ir::FieldRef { .. }
                        | Ir::ValueRef { .. }
                        | Ir::LetRef { .. }
                        | Ir::Import(_)
                        | Ir::Selector { .. }
                        | Ir::Index { .. }
                )
                && let Ok(Some(t)) = self.eng.resolve(e, c.c.env)
            {
                let t = self.rooted_arc(t);
                conj.extend(self.eng.store.v(t).conjuncts.iter().cloned());
                continue;
            }
            conj.push(c.c.clone());
        }
        let (parent, label) = {
            let x = self.eng.store.v(v);
            (x.parent, x.label)
        };
        let x = self.scratch(parent, label, conj);
        if self.is_closed_list(v) && !self.is_closed_list(x) {
            return false;
        }
        self.subsumes_defaults(v, x)
    }

    /// Go's `Vertex.IsClosedList`: a closed list literal was unified in (its length is
    /// fixed, `!ListMarker.IsOpen`), or no literal had an ellipsis and the list is closed
    /// like a struct (`@experiment(openlists)`).
    fn is_closed_list(&mut self, v: VertexId) -> bool {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        if !x.is_list {
            return false;
        }
        if x.extra.as_ref().is_some_and(|e| e.list_len.is_some()) {
            return true;
        }
        let a = x.allowed();
        !x.list_open && !a.is_empty() && a.iter().all(|g| !g.open)
    }

    /// The struct literal conjunct of `v` at `src`, re-evaluated on its own with the parent
    /// and label of `v` (Go's `findConjunctForStruct` + `Finalize`, used for the struct
    /// literals of a disjunction).
    pub fn struct_conjunct_vertex(&mut self, v: VertexId, src: Src) -> Option<VertexId> {
        let cs = self.eng.store.v(v).conjuncts.clone();
        let c = cs.into_iter().find(|c| {
            matches!(c.expr, ConjExpr::Expr(e)
                if matches!(self.eng.prog.ir(e), Ir::Struct(_)) && self.expr_src(e) == Some(src))
        })?;
        // Go: a child environment of `v` (`Environment{Up: c.Env, Vertex: v}`) for the
        // literal; the evaluator makes it when it evaluates the struct conjunct.
        let (parent, label) = {
            let x = self.eng.store.v(v);
            (x.parent, x.label)
        };
        Some(self.scratch(parent, label, vec![c]))
    }
}
