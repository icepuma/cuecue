//! Comprehensions: `for`, `if` and `let` clauses yielding environments for the body.

use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::{Bottom, EvalResult};
use crate::ir::{ArcType, Clause, Comprehension, Decl, ExprId, Ir, Pos};
use crate::label::Label;
use crate::store::Status;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};
use crate::value::Value;

/// What a comprehension evaluated on trial read.
#[derive(Debug, Default, Clone)]
pub(crate) struct Probe {
    /// `(vertex, label)` reads (`None`: its whole field set) and the vertex found.
    reads: Vec<(VertexId, Option<Label>, Option<VertexId>)>,
    /// Vertices first evaluated during the trial.
    pub(crate) expanded: Vec<VertexId>,
}

impl Probe {
    pub(crate) fn read(&mut self, p: VertexId, label: Option<Label>, found: Option<VertexId>) {
        self.reads.push((p, label, found));
    }
}

/// The fields a comprehension body may yield into, by label path.
#[derive(Debug, Default, Clone)]
pub(crate) struct Yields {
    fields: Vec<(Label, Yields)>,
    /// May yield anything below (embeddings, dynamic fields, non-literal values).
    any: bool,
}

impl Yields {
    /// Whether the body may add a conjunct at `path`.
    fn reaches(&self, path: &[Label]) -> bool {
        let mut node = self;
        for l in path {
            if node.any {
                return true;
            }
            match node.fields.iter().find(|(k, _)| k == l) {
                Some((_, n)) => node = n,
                None => return false,
            }
        }
        true
    }
}

impl Engine {
    /// Runs one round of comprehensions. Like Go, a comprehension whose clauses read a field
    /// (or ranges over a field set) that another one, not yet run, may still yield into
    /// waits for it (`for k, v in a.items` before `if c {a: items: x: 1}`). The clauses are
    /// evaluated on trial; a waiting comprehension forgets what the trial evaluated. When
    /// all wait, the first in source order runs.
    pub(crate) fn run_comps(&mut self, ctx: &mut NodeCtx, comps: Vec<Pending>) {
        let yields: Vec<Option<Yields>> = comps
            .iter()
            .map(|p| match p {
                Pending::Comp { comp, .. } => Some(self.yields(comp.body)),
                _ => None,
            })
            .collect();
        if yields.iter().filter(|y| y.is_some()).count() < 2 {
            for p in comps {
                self.run_pending(ctx, p);
            }
            return;
        }
        let mut comps: Vec<Option<Pending>> = comps.into_iter().map(Some).collect();
        let mut left: Vec<usize> = (0..comps.len()).collect();
        while !left.is_empty() {
            let mut waiting = Vec::new();
            for (k, &i) in left.iter().enumerate() {
                let others: Vec<&Yields> = (left[k + 1..].iter().chain(&waiting))
                    .filter_map(|&j| yields[j].as_ref())
                    .collect();
                if let Some(Pending::Comp { comp, env, close }) = &comps[i]
                    && !others.is_empty()
                {
                    let (comp, env) = (comp.clone(), *env);
                    let outer = std::mem::replace(&mut self.ci_cyclic, close.is_cyclic());
                    let waits = self.waits(ctx.v, &comp, env, &others);
                    self.ci_cyclic = outer;
                    if waits {
                        waiting.push(i);
                        continue;
                    }
                }
                if let Some(p) = comps[i].take() {
                    self.run_pending(ctx, p);
                }
            }
            if waiting.len() == left.len() {
                // All wait on each other: Go's `unblockTasks` runs them in the order their
                // waits were registered (the order they were tried). In the first, a field
                // that another may still yield is a pending arc whose parent task is waiting:
                // `cyclic reference to field` (Go's `lookup`, `ArcPending`), which a test
                // against `_|_` passes on.
                let first = waiting.remove(0);
                let others: Vec<Yields> = (waiting.iter())
                    .filter_map(|&j| yields[j].clone())
                    .collect();
                if let Some(p) = comps[first].take() {
                    let outer = self.comp_cycle.replace((ctx.v, others));
                    self.run_pending(ctx, p);
                    self.comp_cycle = outer;
                }
            }
            left = waiting;
        }
    }

    /// A comprehension task of `v` completed, failed or was dropped (see
    /// `Extra::comps_active`).
    pub(crate) fn comp_done(&mut self, v: VertexId) {
        let x = self.store.vm(v).extra();
        debug_assert!(
            x.comps_active > 0,
            "comprehension task count of {v:?} underflows"
        );
        x.comps_active = x.comps_active.saturating_sub(1);
    }

    /// Whether arc `label` of `p` is one that a comprehension waiting in the deadlock being
    /// broken may still yield (see `run_comps`).
    pub(crate) fn pending_comp_arc(&self, p: VertexId, label: Label) -> bool {
        let Some((v, others)) = &self.comp_cycle else {
            return false;
        };
        let Some(mut path) = self.rel_path(*v, p) else {
            return false;
        };
        path.push(label);
        others.iter().any(|y| y.reaches(&path))
    }

    /// Whether `comp` reads something one of `others` may yield into.
    fn waits(&mut self, v: VertexId, comp: &Comprehension, env: EnvId, others: &[&Yields]) -> bool {
        let outer = self.probe.replace(Probe::default());
        // A clause that met a field still being evaluated (a cycle) waits too.
        let ok = match self.yield_envs(comp, env) {
            Ok(_) => true,
            Err(b) => b.code == crate::error::ErrCode::Cycle,
        };
        let probe = std::mem::replace(&mut self.probe, outer).unwrap_or_default();
        let reads = &probe.reads;
        let hit = ok
            && reads.iter().any(|&(p, l, found)| {
                // A vertex only passed through (`a` of `a.b`) is not read itself.
                if l.is_some() && found.is_some_and(|f| reads.iter().any(|r| r.0 == f)) {
                    return false;
                }
                let Some(mut path) = self.rel_path(v, p) else {
                    return false;
                };
                path.extend(l);
                others.iter().any(|y| y.reaches(&path))
            });
        if hit {
            for &w in probe.expanded.iter().rev() {
                if self.store.v(w).status != Status::Expanding {
                    self.reset(w);
                }
            }
        } else if let Some(o) = &mut self.probe {
            o.expanded.extend(probe.expanded);
        }
        hit
    }

    /// A `for` source still being evaluated whose arcs all exist: ranging over it needs only
    /// its field set (`[or([for k, _ in cue {k}])]` inside `cue`'s own pattern).
    fn fields_known_source(&mut self, src: ExprId, env: EnvId) -> Option<VertexId> {
        if !matches!(
            self.prog.ir(src),
            Ir::FieldRef { .. } | Ir::Selector { .. } | Ir::ValueRef { .. }
        ) {
            return None;
        }
        let w = self.resolve(src, env).ok()??;
        let w = self.store.deref(w);
        let x = self.store.v(w);
        (x.status == Status::Expanding
            && x.err.is_none()
            && x.extra.as_ref().is_some_and(|e| e.fields_known))
        .then_some(w)
    }

    /// The labels from `v` down to `p`, if `p` is a regular descendant of `v`.
    fn rel_path(&self, v: VertexId, mut p: VertexId) -> Option<Vec<Label>> {
        let mut path = Vec::new();
        while p != v {
            let x = self.store.v(p);
            if x.is_disjunct {
                return None;
            }
            path.push(x.label);
            p = x.parent?;
        }
        path.reverse();
        Some(path)
    }

    fn yields(&self, e: ExprId) -> Yields {
        let Ir::Struct(sid) = self.prog.ir(e) else {
            return Yields {
                fields: Vec::new(),
                any: true,
            };
        };
        let mut y = Yields::default();
        for d in &self.prog.strukt(*sid).decls {
            match d {
                Decl::Field { label, value, .. } => y.fields.push((*label, self.yields(*value))),
                Decl::Pattern { .. } | Decl::Ellipsis => {}
                Decl::Dynamic { .. } | Decl::Embed(_) | Decl::Comprehension(_) => y.any = true,
            }
        }
        y
    }

    /// Runs a struct comprehension, embedding the body once per yielded environment.
    pub(crate) fn run_comprehension(
        &mut self,
        ctx: &mut NodeCtx,
        comp: &Comprehension,
        env: EnvId,
        close: CloseCtx,
    ) {
        match self.yield_envs(comp, env) {
            Ok(envs) => {
                ctx.progress += 1;
                self.next_comp += 1;
                let prev = std::mem::replace(&mut ctx.comp, self.next_comp);
                for e in envs {
                    self.add_expr(ctx, comp.body, e, close);
                }
                ctx.comp = prev;
                self.comp_done(ctx.v);
            }
            Err(b) => {
                let p = Pending::Comp {
                    comp: Box::new(comp.clone()),
                    env,
                    close,
                };
                self.defer(ctx, p, b);
            }
        }
    }

    /// The environments a comprehension yields, in order.
    pub(crate) fn yield_envs(
        &mut self,
        comp: &Comprehension,
        env: EnvId,
    ) -> EvalResult<Vec<EnvId>> {
        let mut envs = vec![env];
        for cl in &comp.clauses {
            let mut next = Vec::new();
            for e in envs {
                match cl {
                    Clause::If(cond) => {
                        let v = self.eval_expr(*cond, e);
                        match self.concrete(&v) {
                            Value::Bool(true) => next.push(e),
                            Value::Bool(false) => {}
                            Value::Bottom(b) => return Err(b),
                            other => return Err(self.bool_error(*cond, e, &other).arc()),
                        }
                    }
                    Clause::Let { label, expr } => {
                        let b = self.binding_vertex();
                        let a = self.store.push_arc(b, *label);
                        let ax = self.store.vm(a);
                        ax.arc_type = ArcType::Member;
                        ax.conjuncts.push(Conjunct {
                            expr: ConjExpr::Expr(*expr),
                            env: e,
                            close: CloseCtx::default(),
                        });
                        next.push(self.new_env(Some(e), b));
                    }
                    Clause::For {
                        key,
                        value,
                        src,
                        pos: at,
                    } => {
                        let pos = self.prog.pos(*src);
                        let sv = match self.fields_known_source(*src, e) {
                            Some(w) => Value::Vertex(w),
                            None => self.eval_expr(*src, e),
                        };
                        let sv = self.concrete(&sv);
                        let w = match sv {
                            Value::Vertex(w) => self.store.deref(w),
                            Value::Bottom(b) => return Err(b),
                            other => {
                                return Err(self.range_error(*src, &other).at(pos).primary().arc());
                            }
                        };
                        let wx = self.store.v(w);
                        if !(wx.is_struct || wx.is_list) {
                            let b = self.range_error(*src, &Value::Vertex(w));
                            return Err(b.at(pos).primary().arc());
                        }
                        if let Some(pr) = &mut self.probe {
                            pr.read(w, None, Some(w));
                        }
                        let items = self.data_arcs(w);
                        // Go's ForClause.yield: a required field not present is an error.
                        if let Some(b) = self.required_in_for(w, *at, pos) {
                            return Err(b.arc());
                        }
                        for (l, a) in items {
                            let b = self.binding_vertex();
                            if let Some(k) = key {
                                let kv = match l.as_index() {
                                    Some(i) => Value::int(i64::from(i)),
                                    None => Value::str(&l.name(&self.int)),
                                };
                                self.bind(b, *k, kv);
                            }
                            let va = self.store.push_arc(b, *value);
                            self.store.vm(va).forward = Some(a);
                            self.store.vm(va).arc_type = ArcType::Member;
                            next.push(self.new_env(Some(e), b));
                        }
                    }
                }
            }
            envs = next;
        }
        Ok(envs)
    }

    /// Go's `newRequiredFieldInComprehensionError` for the required regular fields of the
    /// source `w` of a `for` clause written at `at`, reached through `src_pos`.
    fn required_in_for(&mut self, w: VertexId, at: Pos, src_pos: Pos) -> Option<Bottom> {
        let required: Vec<VertexId> = (self.store.v(w).arcs.iter().copied())
            .filter(|&a| {
                let ax = self.store.v(a);
                ax.label.is_regular() && ax.arc_type == ArcType::Required
            })
            .collect();
        let mut out: Option<Bottom> = None;
        for a in required {
            let name = self.store.v(a).label.name(&self.int);
            let mut ps = vec![at];
            for c in &self.store.v(a).conjuncts {
                if let ConjExpr::Expr(e) = c.expr {
                    ps.push(self.prog.label_pos(e));
                }
            }
            ps.push(src_pos);
            let b = Bottom::incomplete(format!(
                "missing required field in for comprehension: {name}"
            ))
            .at_all(&ps)
            .primary();
            match &mut out {
                None => out = Some(b),
                Some(o) => o.children.push(b.arc()),
            }
        }
        out
    }

    fn binding_vertex(&mut self) -> VertexId {
        let b = self.store.new_vertex(Label::index(0), None);
        let bx = self.store.vm(b);
        bx.is_struct = true;
        bx.arc_type = ArcType::Member;
        bx.status = crate::store::Status::Final;
        b
    }

    fn bind(&mut self, b: VertexId, label: Label, v: Value) {
        let a = self.store.push_arc(b, label);
        self.stat_detached(a);
        let env = self.root_env();
        let ax = self.store.vm(a);
        ax.arc_type = ArcType::Member;
        ax.conjuncts.push(Conjunct {
            expr: ConjExpr::Value(v),
            env,
            close: CloseCtx::default(),
        });
    }
}

impl Engine {
    /// A `for` source that is not a struct or list (Go's `ForClause.yield`): incomplete while
    /// it may still become one, an error otherwise. Go names the source expression.
    fn range_error(&mut self, src: ExprId, v: &Value) -> Bottom {
        let s = self.fmt_expr(src);
        let k = self.kind_of(v);
        if k.overlaps(crate::kind::Kind::COMPOSITE) {
            Bottom::incomplete(format!(
                "cannot range over {s} (incomplete type {})",
                k.name()
            ))
        } else {
            // Here Go prints the source (`x.Source()`), whose operators are not parenthesized.
            // ponytail: only the outer parentheses are dropped; nested operators keep theirs.
            let s = match self.prog.ir(src) {
                Ir::Binary { .. } | Ir::Unify(..) => s
                    .strip_prefix('(')
                    .and_then(|t| t.strip_suffix(')'))
                    .map_or(s.clone(), str::to_owned),
                _ => s,
            };
            Bottom::eval(format!(
                "cannot range over {s} (found {}, want list or struct)",
                k.name()
            ))
        }
    }

    /// An `if` condition that is not a boolean (Go's `typeError`), reported at the value.
    fn bool_error(&mut self, cond: ExprId, env: EnvId, v: &Value) -> Bottom {
        let s = self.fmt_value(v);
        let k = self.kind_of(v);
        let b = if !self.is_concrete_deep(v) && k.overlaps(crate::kind::Kind::BOOL) {
            Bottom::incomplete(format!("incomplete bool: {s}"))
        } else {
            Bottom::eval(format!("cannot use {s} (type {}) as type bool", k.name()))
        };
        // Go's `Pos(v)`: where the value comes from.
        let refers = matches!(
            self.prog.ir(cond),
            Ir::FieldRef { .. }
                | Ir::Selector { .. }
                | Ir::Index { .. }
                | Ir::LetRef { .. }
                | Ir::ValueRef { .. }
                | Ir::Import(_)
        );
        if !refers {
            return b.at(self.prog.pos(cond)).primary();
        }
        match self.resolve(cond, env) {
            Ok(Some(w)) => {
                let w = self.store.deref(w);
                let pos = self.store.v(w).pos.clone();
                if pos.is_empty() {
                    b
                } else {
                    b.at_all(&pos).primary()
                }
            }
            _ => b,
        }
    }
}
