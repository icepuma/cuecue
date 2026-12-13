//! Comprehensions: `for`, `if` and `let` clauses yielding environments for the body.

use super::fields::{FieldRead, FrozenFields};
use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::{Bottom, EvalResult};
use crate::ir::{ArcType, Clause, Comprehension, Decl, ExprId, Ir, Pos};
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, PostCheck, Status, VertexId};
use crate::value::Value;

/// Go's tryBody. The inline root isolates trial declarations from the eventual target.
#[derive(Clone, Debug)]
pub(crate) struct Trial {
    pub owner: Pos,
    pub root: VertexId,
    pub target: Option<VertexId>,
    pub skip: bool,
}

/// What a comprehension evaluated on trial read.
#[derive(Debug, Default, Clone)]
pub(crate) struct Probe {
    /// A selector records its label and target. A field-set read records
    /// the target alone. A recursive bottom check records neither.
    pub(super) reads: Vec<(VertexId, Option<Label>, Option<VertexId>)>,
    /// Vertices whose evaluation depended on reads during the trial.
    pub(crate) expanded: Vec<VertexId>,
}

impl Probe {
    pub(crate) fn read(&mut self, p: VertexId, label: Option<Label>, found: Option<VertexId>) {
        self.reads.push((p, label, found));
    }
}

/// A vertex whose waiting comprehensions are forced: Go's `unblockTasks` first lets a wait
/// on an arc no task declared find it absent, then freezes a field set iterated over.
#[derive(Debug, Clone)]
pub(crate) struct Unblock {
    pub(crate) v: VertexId,
    pub(crate) freeze: bool,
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
        for (i, l) in path.iter().enumerate() {
            if node.any {
                return true;
            }
            let mut found = node.fields.iter().filter(|(k, _)| k == l);
            let Some((_, child)) = found.next() else {
                return false;
            };
            if found.any(|(_, other)| other.reaches(&path[i + 1..])) {
                return true;
            }
            node = child;
        }
        true
    }
}

impl Engine {
    /// Runs one round of comprehensions. Like Go, a comprehension whose clauses read a field
    /// (or ranges over a field set) that another one, not yet run, may still yield into
    /// waits for it (`for k, v in a.items` before `if c {a: items: x: 1}`). The clauses are
    /// evaluated on trial. Only work that depends on a trial read needs repeating. When
    /// all wait, recursive checks first run the tasks that supply their fields.
    pub(crate) fn run_comps(&mut self, ctx: &mut NodeCtx, comps: Vec<Pending>) {
        let yields: Vec<Option<Yields>> = comps
            .iter()
            .map(|p| match p {
                Pending::Comp { comp, .. } => Some(self.comp_yields(comp)),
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
        let mut producers = vec![None; comps.len()];
        let mut left: Vec<usize> = (0..comps.len()).collect();
        while !left.is_empty() {
            let mut waiting = Vec::new();
            for (k, &i) in left.iter().enumerate() {
                let others: Vec<_> = (left[k + 1..].iter().chain(&waiting))
                    .filter_map(|&j| yields[j].as_ref().map(|y| (j, y)))
                    .collect();
                if let Some(Pending::Comp { comp, env, close }) = &comps[i]
                    && !others.is_empty()
                {
                    let outer = std::mem::replace(&mut self.cycle_refs, close.cycle_refs());
                    producers[i] = self.waits(ctx.v, i, comp, *env, &others);
                    self.cycle_refs = outer;
                    if producers[i].is_some() {
                        waiting.push(i);
                        continue;
                    }
                }
                if let Some(p) = comps[i].take() {
                    self.run_pending(ctx, p);
                }
            }
            if waiting.len() == left.len() {
                // Go runs ready parent tasks on demand during a recursive
                // bottom check. Stop at a producer already on the call stack.
                // Ordinary missing selectors unblock in registration order.
                let mut first = waiting[0];
                while let Some(next) = producers[first].take()
                    && producers[next].is_some()
                {
                    first = next;
                }
                waiting.retain(|&i| i != first);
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

    /// Go's `unblockTasks` for the comprehensions of `ctx` that wait with nothing left to
    /// run: those waiting on an arc that no comprehension declares find it absent, then the
    /// rest run with what they iterate over frozen. Whether that made progress.
    pub(crate) fn unblock(&mut self, ctx: &mut NodeCtx) -> bool {
        if !ctx
            .pending
            .iter()
            .any(|p| matches!(p.0, Pending::Comp { .. }))
        {
            return false;
        }
        let before = ctx.progress;
        for freeze in [false, true] {
            let (comps, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut ctx.pending)
                .into_iter()
                .partition(|p| matches!(p.0, Pending::Comp { .. }));
            ctx.pending = rest;
            // Completed tasks no longer own pending arcs.
            for (p, ..) in comps {
                let outer = self.unblocking.replace(Unblock { v: ctx.v, freeze });
                let hits = self.pending_hits.get();
                let n = ctx.pending.len();
                self.run_pending(ctx, p);
                self.unblocking = outer;
                if freeze
                    && ctx.pending.len() > n
                    && self.pending_hits.get() != hits
                    && let Some((Pending::Comp { comp, .. }, b, _)) = ctx.pending.pop()
                {
                    self.comp_done(ctx.v, comp.body);
                    self.add_err(ctx.v, b);
                    ctx.progress += 1;
                }
            }
            self.drain(ctx);
        }
        ctx.progress != before
    }

    /// Go's pushDownDeps attaches the producers of a field to its
    /// scheduler. A selector needs their declarations before it can
    /// follow a shared value or choose a disjunct.
    pub(super) fn run_parent_tasks(&mut self, w: VertexId) {
        let field = self.store.v(w);
        let Some(p) = field.parent else { return };
        let label = field.label;
        let Some(i) = self.parked.iter().rposition(|c| c.v == p) else {
            return;
        };
        if self.parked[i].comps.is_empty() {
            return;
        }
        let (ready, waiting): (Vec<_>, _) = std::mem::take(&mut self.parked[i].comps)
            .into_iter()
            .partition(|task| {
                let Pending::Comp { comp, .. } = task else {
                    return false;
                };
                std::iter::once(comp.body)
                    .chain(comp.fallback)
                    .any(|b| self.declared_fields(b).any(|(l, _)| l == label))
            });
        self.parked[i].comps = waiting;
        if !ready.is_empty() {
            let mut ctx = std::mem::replace(&mut self.parked[i], NodeCtx::new(p));
            crate::engine::grow_stack(|| self.run_comps(&mut ctx, ready));
            self.parked[i] = ctx;
        }
    }

    fn active_bodies(&self, v: VertexId) -> impl Iterator<Item = ExprId> + '_ {
        self.store
            .v(v)
            .extra
            .iter()
            .flat_map(|x| &x.comps_active)
            .flat_map(|&(body, fallback)| std::iter::once(body).chain(fallback))
    }

    fn declared_fields(&self, body: ExprId) -> impl Iterator<Item = (Label, ExprId)> + '_ {
        let decls = match self.prog.ir(body) {
            Ir::Struct(sid) => self.prog.strukt(*sid).decls.as_slice(),
            _ => &[],
        };
        decls.iter().filter_map(|d| match d {
            Decl::Field { label, value, .. } => Some((*label, *value)),
            _ => None,
        })
    }

    /// Go's pushDownDeps registers literal fields from both branches.
    fn pending_labels(&self, v: VertexId) -> impl Iterator<Item = Label> + '_ {
        self.active_bodies(v)
            .flat_map(|b| self.declared_fields(b))
            .map(|(l, _)| l)
    }

    fn pending_bodies(&self, owner: VertexId, path: &[Label]) -> Vec<ExprId> {
        let mut bodies: Vec<_> = self.active_bodies(owner).collect();
        for &l in path {
            if bodies.is_empty() {
                break;
            }
            bodies = bodies
                .into_iter()
                .flat_map(|b| self.declared_fields(b))
                .filter_map(|(k, body)| (k == l).then_some(body))
                .collect();
        }
        bodies
    }

    /// Go completeAllArcs freezes an absent child when its parent is
    /// validated while a comprehension that can supply it is still running.
    pub(super) fn check_pending_children(&mut self, env: EnvId, w: VertexId, pos: Pos) {
        let owner = self.store.deref(self.store.env(env).vertex);
        self.check_field_dependencies(owner, w, pos, true);
    }

    /// Go `lenBuiltin` calls `IsDefined` on each direct field. Unlike a
    /// comparison with bottom, it does not inspect the fields below it.
    pub(crate) fn check_length_fields(&mut self, w: VertexId, arg: ExprId) {
        if let Some((owner, _)) = self.running_comp {
            let w = self.store.deref(w);
            let pos = match self.frozen_fields.get(&w).map(|f| f.by) {
                Some(FieldRead::Iteration(at)) => at,
                _ => self.prog.pos(arg),
            };
            self.check_field_dependencies(owner, w, pos, false);
        }
    }

    fn check_field_dependencies(
        &mut self,
        owner: VertexId,
        w: VertexId,
        pos: Pos,
        recursive: bool,
    ) {
        if let Some(probe) = &mut self.probe {
            probe.read(w, None, None);
            return;
        }
        let Some(path) = self.rel_path(owner, w) else {
            return;
        };
        let bodies = self.pending_bodies(owner, &path);
        let mut stack: Vec<_> = bodies.into_iter().map(|b| (w, b)).collect();
        while let Some((parent, body)) = stack.pop() {
            let mut missing = None;
            for (l, value) in self.declared_fields(body) {
                if let Some(child) = self
                    .store
                    .arc(parent, l)
                    .filter(|&a| self.store.v(a).arc_type != ArcType::NotPresent)
                {
                    if recursive {
                        stack.push((child, value));
                    }
                } else {
                    missing = Some(l);
                }
            }
            if let Some(l) = missing
                && let Some(path) = self.rel_path(owner, parent)
            {
                let name = l.selector(&self.int);
                let error = Bottom::new(
                    crate::error::ErrCode::Cycle,
                    format!("cyclic reference to field {name}"),
                )
                .at(pos)
                .primary_if_placed()
                .at_all(&self.decl_positions(parent))
                .arc();
                self.store
                    .vm(owner)
                    .extra()
                    .post_checks
                    .push(PostCheck::Frozen { path, error });
            }
        }
    }

    /// Go unblocks reads of absent fields across vertex boundaries. A
    /// suspended guard on another vertex can still supply its declared fields.
    pub(crate) fn absent_now(&self, p: VertexId, label: Label) -> bool {
        let Some(u) = &self.unblocking else {
            return false;
        };
        if u.v == p {
            return !self.pending_labels(p).any(|l| l == label);
        }
        let mut active = self.active_bodies(p).peekable();
        active.peek().is_some() && active.all(|body| !self.yields(body).reaches(&[label]))
    }

    /// Whether arc `label` of `p` is one a comprehension still waiting declares, while
    /// another one is forced: a pending arc whose parent task is blocked.
    pub(crate) fn declared_now(&self, p: VertexId, label: Label) -> bool {
        let hit = (self.unblocking.as_ref())
            .is_some_and(|u| u.v == p && self.pending_labels(p).any(|l| l == label));
        if hit {
            self.pending_hits.set(self.pending_hits.get() + 1);
        }
        hit
    }

    /// A comprehension task of `v` completed, failed or was dropped (see
    /// `Extra::comps_active`).
    pub(crate) fn comp_done(&mut self, v: VertexId, body: ExprId) {
        let tasks = &mut self.store.vm(v).extra().comps_active;
        if let Some(i) = tasks.iter().position(|t| t.0 == body) {
            tasks.swap_remove(i);
        } else {
            debug_assert!(false, "unscheduled comprehension on {v:?}");
        }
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

    /// A recursive check runs the producer of its fields first. Other
    /// blocked tasks wait in registration order and retain their own index.
    fn waits(
        &mut self,
        v: VertexId,
        current: usize,
        comp: &Comprehension,
        env: EnvId,
        others: &[(usize, &Yields)],
    ) -> Option<usize> {
        let outer = self.probe.replace(Probe::default());
        // A clause that met a field still being evaluated (a cycle) waits too.
        let ok = match self.yield_envs(comp, env) {
            Ok(_) => true,
            Err(b) => b.code == crate::error::ErrCode::Cycle,
        };
        let probe = std::mem::replace(&mut self.probe, outer).unwrap_or_default();
        let reads = &probe.reads;
        let wait = reads.iter().find_map(|&(p, l, found)| {
            // A selector prefix (the a of a.b) only leads to another read.
            if !ok || (l.is_some() && found.is_some_and(|f| reads.iter().any(|r| r.0 == f))) {
                return None;
            }
            let mut path = self.rel_path(v, p)?;
            path.extend(l);
            let &(i, _) = others.iter().find(|(_, y)| y.reaches(&path))?;
            Some(if l.is_none() && found.is_none() {
                i
            } else {
                current
            })
        });
        if wait.is_some() {
            for &w in &probe.expanded {
                if self.store.v(w).status != Status::Expanding {
                    self.reset(w);
                }
            }
        } else if let Some(o) = &mut self.probe {
            o.expanded.extend(probe.expanded);
        }
        wait
    }

    /// A loop may refine its source, but may not create a field that
    /// was absent when the loop read the source (Go freeze(fieldSetKnown)).
    pub(super) fn freeze_fields(&mut self, w: VertexId, by: FieldRead) {
        let x = self.store.v(w);
        if self.probe.is_some() || !x.is_struct || self.frozen_fields.contains_key(&w) {
            return;
        }
        let Some((owner, _)) = self.running_comp else {
            return;
        };
        // A running task reads its own in-progress struct directly. Only
        // a loop or a suspended read fixes that field set.
        if owner == w && matches!(by, FieldRead::Reference(Pos::NONE)) {
            return;
        }
        let path = self.rel_path(owner, w);
        if x.status != Status::Expanding && path.is_none() {
            return;
        }
        let mut labels: crate::hash::FxSet<_> =
            x.arcs.iter().map(|&a| self.store.v(a).label).collect();
        labels.extend(self.pending_labels(w));
        if let Some(path) = path
            && !path.is_empty()
        {
            for body in self.pending_bodies(owner, &path) {
                labels.extend(self.declared_fields(body).map(|(l, _)| l));
            }
        }
        self.frozen_fields.insert(w, FrozenFields { by, labels });
    }

    /// A for clause needs the field set. A stronger read would resume
    /// unrelated tasks and may report their errors at the loop.
    fn for_source(&mut self, src: ExprId, env: EnvId) -> Value {
        let outer = std::mem::replace(&mut self.in_for_source, true);
        let value = crate::engine::grow_stack(|| {
            self.eval_expr_inner(src, env, super::expr::ReadMode::ForSource)
        });
        self.in_for_source = outer;
        if let Value::Vertex(w) = value
            && self.store.v(w).has_deferred_tasks()
        {
            return value;
        }
        self.concrete(&value)
    }

    pub(super) fn fields_known_source(&self, w: VertexId) -> Option<Value> {
        let x = self.store.v(w);
        if x.has_deferred_tasks() {
            return Some(self.current_value(w));
        }
        // A nested list task can resume while the outer guard is
        // unblocking. Its source is the guard's frozen field set.
        let frozen =
            self.running_comp
                .is_some_and(|(v, at)| v == w && !at.is_none())
                || self.unblocking.as_ref().is_some_and(|u| {
                    u.freeze && (u.v == w || self.active_bodies(w).next().is_some())
                });
        (x.status == Status::Expanding
            && x.err.is_none()
            && (frozen || x.extra.as_ref().is_some_and(|e| e.fields_known)))
        .then_some(Value::Vertex(w))
    }

    /// The labels from `v` down to `p`, if `p` is a regular descendant of `v`.
    pub(crate) fn rel_path(&self, v: VertexId, mut p: VertexId) -> Option<Vec<Label>> {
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

    fn comp_yields(&self, comp: &Comprehension) -> Yields {
        let mut y = self.yields(comp.body);
        if let Some(fb) = comp.fallback {
            let other = self.yields(fb);
            y.any |= other.any;
            y.fields.extend(other.fields);
        }
        y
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
        if ctx.guards_replayed {
            self.comp_done(ctx.v, comp.body);
            return;
        }
        self.wait_target.set(None);
        let waits = self.waits.get();
        // Go unblockTasks records the task that forced the field set.
        let at = self
            .unblocking
            .as_ref()
            .filter(|u| u.freeze && u.v == ctx.v)
            .map_or(Pos::NONE, |_| comp.pos);
        let outer = self.running_comp.replace((ctx.v, at));
        // A guard reading its own value can start a pending disjunction.
        let r = if ctx.disjunctions.is_empty() {
            self.yield_envs(comp, env)
        } else {
            self.parked(ctx, |s| s.yield_envs(comp, env))
        };
        self.running_comp = outer;
        if ctx.guards_replayed {
            // The overlays ran all guards. Only the read that started the
            // disjunction can still report an error on the original node.
            self.comp_done(ctx.v, comp.body);
            if let Err(b) = r
                && self.store.v(ctx.v).err.is_some()
            {
                self.add_err(ctx.v, b);
            }
            return;
        }
        // Go's blocked parent task: a wait on another vertex still being evaluated.
        let on = self
            .wait_target
            .take()
            .filter(|&w| w != ctx.v && self.store.v(w).status == Status::Expanding);
        let on = on.filter(|_| {
            r.as_ref()
                .is_err_and(|b| b.code == crate::error::ErrCode::Cycle)
        });
        let had = self
            .store
            .v(ctx.v)
            .extra
            .as_ref()
            .is_some_and(|e| !e.blocked.is_empty());
        if on.is_some() || had {
            let body = comp.body;
            let labels = match on {
                Some(_) => self
                    .comp_yields(comp)
                    .fields
                    .into_iter()
                    .map(|f| f.0)
                    .collect(),
                None => Vec::new(),
            };
            let x = self.store.vm(ctx.v).extra();
            x.blocked.retain(|b| b.0 != body);
            if let Some(w) = on {
                x.blocked.push((body, w, labels));
            }
        }
        match r {
            Ok((body, envs)) => {
                ctx.progress += 1;
                self.next_comp += 1;
                let prev = std::mem::replace(&mut ctx.comp, self.next_comp);
                for e in envs {
                    self.add_expr(ctx, body, e, close);
                }
                ctx.comp = prev;
                self.comp_done(ctx.v, comp.body);
            }
            // A forced lookup of a pending arc reports a cycle immediately.
            // There is no suspended read to retry after a sibling adds it.
            Err(b)
                if b.code == crate::error::ErrCode::Cycle
                    && self.waits.get() == waits
                    && self.comp_cycle.as_ref().is_some_and(|(v, _)| *v == ctx.v) =>
            {
                self.comp_done(ctx.v, comp.body);
                self.add_err(ctx.v, b);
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
    ) -> EvalResult<(ExprId, Vec<EnvId>)> {
        let mut envs = vec![env];
        for cl in &comp.clauses {
            let mut next = Vec::new();
            for e in envs {
                match cl {
                    Clause::If(cond, pos) => {
                        let v = self.eval_scalar(*cond, e);
                        match self.concrete(&v) {
                            Value::Bool(true) => next.push(e),
                            Value::Bool(false) => {}
                            Value::Bottom(b) => return Err(b),
                            other => {
                                // Go typeError uses the clause as the primary source
                                // for a type mismatch and the value for incompleteness.
                                let mut err = self.bool_error(*cond, e, &other);
                                if !err.is_incomplete() {
                                    err = err.first_at(*pos).primary();
                                }
                                return Err(err.arc());
                            }
                        }
                    }
                    Clause::Let { label, expr } => {
                        next.push(self.bind_expression(e, *label, *expr));
                    }
                    Clause::Try { pos, binding } => {
                        let expr = binding.map_or(comp.body, |(_, x)| x);
                        let root = self.inline_vertex(e, &[(expr, e)]);
                        let target = binding.is_none().then(|| self.store.env(env).vertex);
                        self.trials.push(Trial {
                            owner: *pos,
                            root,
                            target,
                            skip: false,
                        });
                        self.finalize(root);
                        let trial = self.trials.pop().expect("active try body");
                        if !trial.skip {
                            // Yield fresh conjuncts, so constraints on the target
                            // apply when the successful expression is evaluated.
                            next.push(match binding {
                                Some((label, x)) => self.bind_expression(e, *label, *x),
                                None => e,
                            });
                        }
                    }
                    Clause::For {
                        key,
                        value,
                        src,
                        source,
                        pos: at,
                    } => {
                        let pos = self.prog.pos(*src);
                        let w = match self.for_source(*src, e) {
                            Value::Vertex(w) => self.store.deref(w),
                            Value::Bottom(b) => return Err(b),
                            other => {
                                return Err(self
                                    .range_error(*src, source, &other)
                                    .at(pos)
                                    .primary()
                                    .arc());
                            }
                        };
                        let wx = self.store.v(w);
                        if !(wx.is_struct || wx.is_list) {
                            let b = self.range_error(*src, source, &Value::Vertex(w));
                            return Err(b.at(pos).primary().arc());
                        }
                        if let Some(pr) = &mut self.probe {
                            pr.read(w, None, Some(w));
                        }
                        self.freeze_fields(w, FieldRead::Iteration(*at));
                        // Go's ForClause.yield requests arcTypeKnown even when
                        // the body never reads the value.
                        for i in 0..self.store.v(w).arcs.len() {
                            let a = self.store.v(w).arcs[i];
                            if self.store.v(a).label.is_data() {
                                self.schedule_arc(a);
                            }
                        }
                        let items = self.known_data_arcs(w);
                        // Go's ForClause.yield: a required field not present is an error.
                        if let Some(b) = self.required_in_for(w, *at, pos) {
                            return Err(b.arc());
                        }
                        for (l, a) in items {
                            self.stat_escape(a);
                            let b = self.binding_vertex();
                            if let Some(k) = key {
                                let kv = match l.as_index() {
                                    Some(i) => Value::int(i64::from(i)),
                                    None => Value::str(&l.name(&self.int)),
                                };
                                self.bind(b, *k, kv, *at);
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
        if envs.is_empty()
            && let Some(fb) = comp.fallback
        {
            return Ok((fb, vec![env]));
        }
        Ok((comp.body, envs))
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

    fn bind_expression(&mut self, env: EnvId, label: Label, expr: ExprId) -> EnvId {
        let b = self.binding_vertex();
        // Go's LetClause.yield gives the binding no parent of its own.
        let a = self.store.new_vertex(label, None);
        self.store.vm(b).arcs.push(a);
        let ax = self.store.vm(a);
        ax.dynamic_binding = true;
        ax.arc_type = ArcType::Member;
        ax.conjuncts.push(Conjunct {
            expr: ConjExpr::Expr(expr),
            env,
            close: CloseCtx::default(),
        });
        self.new_env(Some(env), b)
    }

    fn binding_vertex(&mut self) -> VertexId {
        let b = self.store.new_vertex(Label::index(0), None);
        let bx = self.store.vm(b);
        bx.is_struct = true;
        bx.arc_type = ArcType::Member;
        bx.status = crate::store::Status::Final;
        b
    }

    fn bind(&mut self, b: VertexId, label: Label, v: Value, pos: Pos) {
        let a = self.store.push_arc(b, label);
        self.stat_detached(a);
        let env = self.root_env();
        let ax = self.store.vm(a);
        ax.arc_type = ArcType::Member;
        ax.conjuncts.push(Conjunct {
            // Go creates the key literal with the for clause as its source.
            expr: ConjExpr::Value(v, pos),
            env,
            close: CloseCtx::default(),
        });
    }
}

impl Engine {
    /// A `for` source that is not a struct or list (Go's `ForClause.yield`): incomplete while
    /// it may still become one, an error otherwise. Go names the source expression.
    fn range_error(&mut self, src: ExprId, source: &str, v: &Value) -> Bottom {
        let k = self.kind_of(v);
        if k.overlaps(crate::kind::Kind::COMPOSITE) {
            let s = self.fmt_expr(src);
            Bottom::incomplete(format!(
                "cannot range over {s} (incomplete type {})",
                k.name()
            ))
        } else {
            Bottom::eval(format!(
                "cannot range over {source} (found {}, want list or struct)",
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
