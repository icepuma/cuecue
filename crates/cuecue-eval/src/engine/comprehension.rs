//! Comprehensions: `for`, `if` and `let` clauses yielding environments for the body.

use super::fields::{FieldRead, FrozenFields};
use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::{Bottom, EvalResult, Message, MessageArg};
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

/// A vertex whose waiting comprehensions are forced: Go's `unblockTasks` first lets a wait
/// on an arc no task declared find it absent, then freezes a field set iterated over.
#[derive(Debug, Clone)]
pub(crate) struct Unblock {
    pub(crate) v: VertexId,
    pub(crate) freeze: bool,
}

impl Engine {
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
                let hits = self.pending_hits;
                let n = ctx.pending.len();
                self.run_pending(ctx, p);
                self.unblocking = outer;
                if freeze
                    && ctx.pending.len() > n
                    && self.pending_hits != hits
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
    pub(super) fn run_parent_tasks(&mut self, w: VertexId, field_set: bool) {
        let Some(p) = self
            .running_comp
            .map(|(v, ..)| v)
            .or(self.store.v(w).parent)
        else {
            return;
        };
        self.run_arc_producers(p, w, field_set);
    }

    pub(super) fn run_arc_producers(&mut self, p: VertexId, w: VertexId, field_set: bool) {
        let Some(i) = self.parked.iter().rposition(|c| c.v == p) else {
            return;
        };
        if self.parked[i].comps.is_empty() || p == w {
            return;
        }
        let Some(path) = self.rel_path(p, w) else {
            return;
        };
        // Remove a task before running it. Its clauses can start another
        // producer, and its body can register additional parent tasks.
        while let Some(j) = self.parked[i]
            .comps
            .iter()
            .position(|(task, _)| self.task_produces(task, &path, field_set))
        {
            let mut ctx = self.parked.remove(i);
            let (task, _) = ctx.comps.remove(j).expect("ready parent task");
            crate::engine::grow_stack(|| self.run_pending(&mut ctx, task));
            self.parked.insert(i, ctx);
        }
        if field_set {
            self.run_unstarted(p, Pos::NONE);
        }
    }

    /// Go's scheduler selects tasks by the conditions they complete.
    /// A lookup also runs the parent tasks of the arc it actually reads.
    pub(super) fn run_lookup_producers(&mut self, ctx: &mut NodeCtx, label: Option<Label>) {
        while ctx.disjunctions.is_empty()
            && ctx.only_pending_guards()
            && self.store.v(ctx.v).err.is_none()
            && let Some(i) = ctx.comps.iter().position(|(task, output)| {
                output.field_conjuncts
                    || label.is_some_and(|l| output.value || self.task_produces(task, &[l], false))
            })
        {
            let (task, _) = ctx.comps.remove(i).expect("ready producer");
            crate::engine::grow_stack(|| self.run_pending(ctx, task));
            self.drain(ctx);
        }
    }

    pub(super) fn has_ready_producer(&self, p: VertexId, label: Label) -> bool {
        self.parked.iter().rev().filter(|c| c.v == p).any(|ctx| {
            ctx.comps
                .iter()
                .any(|(task, _)| self.task_produces(task, &[label], false))
        })
    }

    fn task_produces(&self, task: &Pending, path: &[Label], field_set: bool) -> bool {
        let Pending::Comp { comp, .. } = task else {
            return false;
        };
        std::iter::once(comp.body)
            .chain(comp.fallback)
            .any(|b| self.produces(b, path, field_set))
    }

    pub(super) fn produces(&self, body: ExprId, path: &[Label], field_set: bool) -> bool {
        let Some((first, rest)) = path.split_first() else {
            return true;
        };
        let Ir::Struct(sid) = self.prog.ir(body) else {
            return false;
        };
        self.prog.strukt(*sid).decls.iter().any(|d| match d {
            Decl::Dynamic { .. } => field_set,
            Decl::Embed(body) => {
                crate::engine::grow_stack(|| self.produces(*body, path, field_set))
            }
            Decl::Field { label, value, .. } if label == first => {
                crate::engine::grow_stack(|| self.produces(*value, rest, field_set))
            }
            Decl::Comprehension(c) => std::iter::once(c.body)
                .chain(c.fallback)
                .any(|b| crate::engine::grow_stack(|| self.produces(b, path, field_set))),
            _ => false,
        })
    }

    /// Exclude the current guard when deciding whether to wait for
    /// another task. During cycle resolution all pending bodies count.
    pub(super) fn pending_producer(
        &self,
        owner: VertexId,
        p: VertexId,
        label: Label,
        exclude: Option<ExprId>,
    ) -> bool {
        let Some(mut path) = self.rel_path(owner, p) else {
            return false;
        };
        path.push(label);
        self.store
            .v(owner)
            .comps()
            .into_iter()
            .flat_map(|x| &x.active)
            .filter(|(body, _)| Some(*body) != exclude)
            .flat_map(|&(body, fallback)| std::iter::once(body).chain(fallback))
            .any(|b| self.produces(b, &path, false))
    }

    pub(super) fn active_bodies(&self, v: VertexId) -> impl Iterator<Item = ExprId> + '_ {
        self.store
            .v(v)
            .comps()
            .into_iter()
            .flat_map(|x| &x.active)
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
        if let Some((owner, ..)) = self.running_comp {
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
                    .checks_mut()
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
        self.guards_exclude(p, label)
    }

    pub(super) fn guards_exclude(&self, p: VertexId, label: Label) -> bool {
        let mut active = self.active_bodies(p).peekable();
        active.peek().is_some()
            && active.all(|body| {
                let Ir::Struct(sid) = self.prog.ir(body) else {
                    return false;
                };
                self.prog.strukt(*sid).decls.iter().all(|d| match d {
                    Decl::Field { label: l, .. } => *l != label,
                    Decl::Pattern { .. } | Decl::Ellipsis => true,
                    _ => false,
                })
            })
    }

    /// Whether arc `label` of `p` is one a comprehension still waiting declares, while
    /// another one is forced: a pending arc whose parent task is blocked.
    pub(crate) fn declared_now(&mut self, p: VertexId, label: Label) -> bool {
        let hit = self.unblocking.as_ref().is_some_and(|u| {
            self.pending_producer(u.v, p, label, None)
                || self
                    .yielding_guard
                    .is_some_and(|(owner, body)| owner == p && self.produces(body, &[label], false))
        });
        if hit {
            self.pending_hits += 1;
        }
        hit
    }

    /// A comprehension task of `v` completed, failed or was dropped (see
    /// `Comprehensions::active`).
    pub(crate) fn comp_done(&mut self, v: VertexId, body: ExprId) {
        let tasks = &mut self.store.vm(v).comps_mut().active;
        if let Some(i) = tasks.iter().position(|t| t.0 == body) {
            tasks.swap_remove(i);
        } else {
            debug_assert!(false, "unscheduled comprehension on {v:?}");
        }
    }

    /// A loop may refine its source, but may not create a field that
    /// was absent when the loop read the source (Go freeze(fieldSetKnown)).
    pub(super) fn freeze_fields(&mut self, w: VertexId, by: FieldRead) {
        self.record_read(w, None);
        let x = self.store.v(w);
        if !x.is_struct || self.frozen_fields.contains_key(&w) {
            return;
        }
        let Some((owner, ..)) = self.running_comp else {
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
    fn for_source(&mut self, src: ExprId, env: EnvId, at: Pos) -> Value {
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
        self.require_default(&value, at)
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
                .is_some_and(|(v, at, ..)| v == w && !at.is_none())
                || self.unblocking.as_ref().is_some_and(|u| {
                    u.freeze && (u.v == w || self.active_bodies(w).next().is_some())
                });
        (x.status == Status::Expanding && x.err.is_none() && (frozen || x.fields_known))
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

    /// Runs a struct comprehension, embedding the body once per yielded environment.
    pub(crate) fn run_comprehension(
        &mut self,
        ctx: &mut NodeCtx,
        comp: &Comprehension,
        env: EnvId,
        close: CloseCtx,
    ) {
        if ctx.alternatives_evaluated {
            self.comp_done(ctx.v, comp.body);
            return;
        }
        self.wait_target = None;
        // Go unblockTasks records the task that forced the field set.
        let at = self
            .unblocking
            .as_ref()
            .filter(|u| u.freeze && u.v == ctx.v)
            .map_or(Pos::NONE, |_| comp.pos);
        let outer = self.running_comp.replace((ctx.v, at, comp.body));
        // A guard reading its own value can start a pending disjunction.
        let r = if ctx.disjunctions.is_empty() && ctx.comps.is_empty() && ctx.queue.is_empty() {
            self.with_reader(ctx.v, |s| s.yield_envs(comp, env, None))
        } else {
            self.parked(ctx, |s| s.yield_envs(comp, env, None))
        };
        self.running_comp = outer;
        if ctx.alternatives_evaluated {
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
            .comps()
            .is_some_and(|e| !e.blocked.is_empty());
        if on.is_some() || had {
            let body = comp.body;
            let labels = match on {
                Some(_) => std::iter::once(comp.body)
                    .chain(comp.fallback)
                    .flat_map(|b| self.declared_fields(b))
                    .map(|(label, _)| label)
                    .collect(),
                None => Vec::new(),
            };
            let x = self.store.vm(ctx.v).comps_mut();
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
        list_prefix: Option<usize>,
    ) -> EvalResult<(ExprId, Vec<EnvId>)> {
        let mut envs = vec![env];
        for (index, cl) in comp.clauses.iter().enumerate() {
            // Intermediate clauses can be filtered later. Only the last
            // clause emits elements into the destination list.
            let prefix = list_prefix.filter(|_| index + 1 == comp.clauses.len());
            let mut next = Vec::new();
            for e in envs {
                self.check_host_limits()?;
                match cl {
                    Clause::If(cond, pos) => {
                        let mut source = None;
                        let v = self.eval_with_source(
                            *cond,
                            e,
                            super::expr::ReadMode::Scalar,
                            &mut source,
                        );
                        match self.require_default(&v, *pos) {
                            Value::Bool(true) => next.push(e),
                            Value::Bool(false) => {}
                            Value::Bottom(b) => return Err(b),
                            other => {
                                // Go typeError uses the clause as the primary source
                                // for a type mismatch and the value for incompleteness.
                                let mut err = self.bool_error(*cond, source, &v, &other);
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
                        let w = match self.for_source(*src, e, *at) {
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
                        self.freeze_fields(w, FieldRead::Iteration(*at));
                        // Membership is fixed. Resolve any producers that
                        // can still contribute values to the member arcs.
                        if self
                            .store
                            .v(w)
                            .extra
                            .as_ref()
                            .and_then(|e| e.deferred_tasks.as_ref())
                            .is_some_and(|ctx| ctx.comps.iter().any(|(_, output)| output.reserved))
                        {
                            self.expand(w);
                        }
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
                            self.check_host_limits()?;
                            if let Some(len) = prefix {
                                self.check_list_size(
                                    len.saturating_add(next.len()).saturating_add(1),
                                )?;
                            }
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
                if let Some(len) = prefix {
                    self.check_list_size(len.saturating_add(next.len()))?;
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
    fn bool_error(
        &mut self,
        cond: ExprId,
        source: Option<VertexId>,
        raw: &Value,
        v: &Value,
    ) -> Bottom {
        let s = self.fmt_value(v);
        let k = self.kind_of(v);
        let pending = source.filter(|&w| self.store.v(w).has_deferred_tasks());
        let b = if k.overlaps(crate::kind::Kind::BOOL) && !self.is_concrete_deep(v) {
            Bottom::incomplete(format!("incomplete bool: {s}"))
        } else {
            let mismatch =
                |text: &str| format!("cannot use {text} (type {}) as type bool", k.name());
            let mut err = Bottom::eval(mismatch(&s));
            // Go's typeError keeps the operand until the diagnostic is
            // printed. Children can finish after the guard has failed.
            if let Value::Vertex(w) = *v
                && (self.store.v(w).status != Status::Final || pending.is_some())
                && (self.store.v(w).is_list || self.store.v(w).is_struct)
            {
                err.deferred().message = Some(Message {
                    start: 0,
                    format: mismatch("%s").into_bytes(),
                    args: vec![MessageArg::Vertex(self.message_value(w))],
                });
            }
            err
        };
        // A pending literal with no reserved arcs still has the implicit
        // top value, which has no source. A struct keeps its conjuncts.
        let positions = match pending {
            Some(_) if matches!(v, Value::Top) => Vec::new(),
            Some(w) => self.node_positions(w),
            None => self.operand_positions(raw, cond, source),
        };
        b.at_all(&positions).primary_if_placed()
    }
}
