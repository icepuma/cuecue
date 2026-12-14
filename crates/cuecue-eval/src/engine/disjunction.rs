//! Disjunctions: evaluating each disjunct in its own vertex, eliminating failures, defaults.
//!
//! The disjunctions found in a vertex `v` fold left into a cross product, as in Go's
//! `processDisjunctions`: a disjunct vertex holds all of `v`'s conjuncts with the terms chosen
//! so far, the later disjunctions deferred. Disjunctions nested in a chosen term are expanded
//! inside the disjunct vertex, which then is a disjunction itself, and are unrolled.

use std::sync::Arc;

use crate::engine::Engine;
use crate::engine::expr::ReadMode;
use crate::engine::unify::NodeCtx;
use crate::error::{Bottom, ErrCode};
use crate::ir::{ArcType, BoundOp, Decl, ExprId, Ir, Pos};
use crate::kind::{DefaultMode, Kind};
use crate::store::{ConjExpr, Conjunct, DisjKey, Disjunct, EnvId, PatternFilter, Status, VertexId};
use crate::value::Value;

struct PatternGroup {
    filter: Value,
    terms: Vec<(Option<ExprId>, EnvId)>,
}

/// Go's `CheckStructural`, with `IgnoreClosedness` and `IgnoreVacuous` when comparing
/// finalized disjuncts and `sharedByIdentity` inside patterns.
#[derive(Default)]
struct Comparison {
    disjunction: bool,
    pattern: bool,
    ancestors: Vec<(VertexId, VertexId)>,
}

/// A result of the cross product so far (Go's disjunct `nodeContext`): the terms chosen,
/// the default mode (`defaultMode`) and that of the last term (`origDefaultMode`).
struct Partial {
    /// The overlay owns its immutable choices, even when its value forwards.
    choice_owner: VertexId,
    mode: DefaultMode,
    orig: DefaultMode,
    value: Value,
}

/// Go's `combineDefault2`.
fn combine_default2(a: DefaultMode, b: DefaultMode, drop_a: bool, drop_b: bool) -> DefaultMode {
    let a = if drop_a { DefaultMode::Maybe } else { a };
    let b = if drop_b { DefaultMode::Maybe } else { b };
    a.unify(b)
}

/// See [`Engine::inserted`].
struct Inserted {
    kind: Kind,
    has_top: bool,
    scalars: Vec<Value>,
    checks: Vec<Value>,
    tasks: Vec<(u8, u32)>,
    fields: crate::hash::FxMap<crate::label::Label, (ArcType, Vec<Conjunct>)>,
}

impl Engine {
    /// Go's runTask applies only the known kinds when an ancestor cycle
    /// would send a disjunct back into its own evaluation.
    pub(super) fn apply_disjunction_kinds(&mut self, ctx: &NodeCtx) {
        for d in &ctx.disjunctions {
            let Some((first, _)) = d.terms.first() else {
                continue;
            };
            // Go's addResolver registered this requirement before runTask
            // skipped the alternatives. None of their fields supply evidence.
            self.ensure_groups(ctx.v, first.close.group);
            let mut k = Kind::BOTTOM;
            for (term, _) in &d.terms {
                k = k | match &term.expr {
                    ConjExpr::Expr(e) => match self.prog.ir(*e) {
                        Ir::Struct(s) if !self.prog.strukt(*s).has_embed() => Kind::STRUCT,
                        Ir::List { .. } => Kind::LIST,
                        Ir::Basic(k) => *k,
                        Ir::Null => Kind::NULL,
                        Ir::Bool(_) => Kind::BOOL,
                        Ir::Num(n) => crate::num::kind(n),
                        Ir::Str(_) => Kind::STRING,
                        Ir::Bytes(_) => Kind::BYTES,
                        _ => Kind::TOP,
                    },
                    ConjExpr::Value(Value::Func(..), _) => Kind::TOP,
                    ConjExpr::Value(Value::Vertex(v), _) => self.store.v(self.store.deref(*v)).kind,
                    ConjExpr::Value(val, _) => val.scalar_kind(),
                };
            }
            if k != Kind::TOP {
                let (lit, pos) = match first.expr {
                    ConjExpr::Expr(e) => (Some(e), self.prog.pos(e)),
                    ConjExpr::Value(_, pos) => (None, pos),
                };
                self.meet_kind_only(ctx.v, k, lit, pos, first.close.def.id);
            }
        }
    }

    /// Go's `processDisjunctions`: the disjunctions of `v` fold left into a cross product.
    /// Each step evaluates every partial result with each term of the next disjunction (the
    /// later disjunctions deferred), drops failures and duplicates, and combines default
    /// modes as Go's `crossProduct` does. Disjunctions nested in a chosen term are expanded
    /// inside its disjunct vertex and unrolled here.
    pub(crate) fn process_disjunctions(&mut self, ctx: &mut NodeCtx) {
        let v = ctx.v;
        // Go's c.src is the operand that started this pending disjunction.
        let source = ctx
            .waiting_disjunctions
            .first()
            .map_or(ctx.disjunction_source, |w| w.1);
        let source = match self.operand_source {
            Some((target, pos)) if source.is_none() && self.is_ancestor(target, v) => pos,
            _ => source,
        };
        self.stat_save_resolvers(ctx);
        // Each task processes only the alternatives it received. Later
        // declarations enter the same scheduler after this batch.
        let disjs = std::mem::take(&mut ctx.disjunctions);
        let ex = self.store.v(v).extra.as_ref();
        // Within a disjunct, the disjunctions it leaves to later steps of the enclosing cross
        // product stay left out in its own disjuncts.
        let inherited: Vec<DisjKey> = ex.map_or_default(|e| e.deferred.clone());
        let left = ex.map_or(DefaultMode::Maybe, |e| e.left_mode);
        let mut cross = vec![Partial {
            choice_owner: v,
            mode: left,
            orig: DefaultMode::Maybe,
            value: Value::Vertex(v),
        }];
        // Go: within a disjunct that is only attempted (an earlier step of an enclosing cross
        // product), no step finalizes, as more conjuncts may still come.
        let outer_attempt = self.outer_attempt_only(v);
        let mut user_errors = Vec::new();
        for (k, d) in disjs.iter().enumerate() {
            let last = k + 1 == disjs.len() && !outer_attempt;
            let deferred: Vec<DisjKey> = (inherited.iter().copied())
                .chain(disjs[k + 1..].iter().map(|x| x.key))
                .collect();
            // Go's collectErrors keeps the last failure for each right-hand
            // alternative. Explicit error() calls survive across all steps.
            let mut errors = vec![None; d.terms.len()];
            let mut tmp: Vec<(Partial, VertexId)> = Vec::new();
            let (mut left_drops, mut right_drops) = (true, true);
            for p in &cross {
                for (j, (_, marked)) in d.terms.iter().enumerate() {
                    let m = DefaultMode::of_term(d.has_defaults, *marked);
                    let prior = self
                        .store
                        .v(p.choice_owner)
                        .extra
                        .as_ref()
                        .map_or_default(|e| e.choices.as_slice());
                    let mut choices = Vec::with_capacity(prior.len() + 1);
                    choices.extend_from_slice(prior);
                    choices.push((d.key, u32::try_from(j).unwrap_or(u32::MAX)));
                    let dv = self.disjunct_vertex(v, choices, &deferred, p.mode, !last);
                    if let Value::Vertex(previous) = p.value
                        && previous != v
                    {
                        // Go's overlay copies external waits without requeueing
                        // the task on a sibling's scheduler.
                        let wait = self
                            .store
                            .v(previous)
                            .extra
                            .as_ref()
                            .map_or_default(|e| e.scalar_waits.clone());
                        let ex = self.store.vm(dv).extra();
                        ex.previous = Some(previous);
                        ex.scalar_waits = wait;
                    }
                    // Until the last step a disjunct misses the deferred disjunctions: like
                    // Go's `attemptOnly`, it is only expanded, and only its own errors that no
                    // further conjunct can resolve eliminate it.
                    self.enter_disjunct(v, dv);
                    for (waiting, _, mode) in std::mem::take(&mut ctx.waiting_disjunctions) {
                        if mode == ReadMode::Scalar {
                            self.scalar_readers.entry(dv).or_default().push(waiting);
                        } else {
                            crate::engine::grow_stack(|| self.complete_tasks(waiting));
                        }
                    }
                    if last {
                        self.finalize(dv);
                    } else {
                        self.expand(dv);
                    }
                    self.leave_disjunct(v);
                    let created = dv;
                    let dv = self.store.deref(dv);
                    let err = if last {
                        self.hard_error(dv)
                    } else {
                        self.store
                            .v(dv)
                            .err
                            .clone()
                            .filter(|e| !e.is_incomplete() && e.code != ErrCode::Cycle)
                    };
                    if let Some(e) = err {
                        if e.code == ErrCode::User {
                            user_errors.push(e);
                            errors[j] = None;
                        } else {
                            errors[j] = Some(e);
                        }
                        // Go's `freeDisjunct` of a failed disjunct.
                        self.stat_free_tree(created);
                        continue;
                    }
                    if p.mode == DefaultMode::Is || p.orig == DefaultMode::Is {
                        left_drops = false;
                    }
                    if m == DefaultMode::Is {
                        right_drops = false;
                    }
                    // The disjunct's own disjunctions may have set its mode (Go's
                    // `n.defaultMode` of the disjunct node).
                    let own = self
                        .store
                        .v(created)
                        .extra
                        .as_ref()
                        .and_then(|e| e.own_mode);
                    let mode = own.unwrap_or(p.mode);
                    // A nested disjunction reduced to one alternative
                    // contributes its own choices to the next product.
                    let choice_owner = if dv != created
                        && self.store.v(dv).is_disjunct
                        && self.store.v(dv).extra.is_some()
                        && self.is_ancestor(created, dv)
                    {
                        dv
                    } else {
                        created
                    };
                    let r = Partial {
                        choice_owner,
                        mode,
                        orig: m,
                        // Keep the sharing edge. Evaluation follows it, but the
                        // printer needs the original vertex for a shared reference.
                        value: Value::Vertex(self.store.deref_unshared(created)),
                    };
                    tmp.push((r, dv));
                }
            }
            let mut dst: Vec<Partial> = Vec::with_capacity(tmp.len());
            let mut non_maybe = false;
            for (r, dv) in tmp {
                if self.store.v(dv).is_disjunction {
                    // Unroll the disjunctions nested in the chosen term.
                    for x in self.store.v(dv).disjuncts().to_vec() {
                        let m = r.orig.unify(x.mode);
                        let mode = combine_default2(r.mode, m, left_drops, false);
                        non_maybe |= mode != DefaultMode::Maybe;
                        let choice_owner = match &x.value {
                            Value::Vertex(w)
                                if self.store.v(self.store.deref(*w)).extra.is_some() =>
                            {
                                self.store.deref(*w)
                            }
                            _ => r.choice_owner,
                        };
                        let x = Partial {
                            choice_owner,
                            mode,
                            orig: r.orig,
                            value: x.value,
                        };
                        self.append_disjunct(&mut dst, x);
                    }
                } else {
                    let mode = combine_default2(r.mode, r.orig, left_drops, right_drops);
                    self.append_disjunct(&mut dst, Partial { mode, ..r });
                }
            }
            if non_maybe {
                for r in &mut dst {
                    if r.mode == DefaultMode::Maybe {
                        r.mode = DefaultMode::Not;
                    }
                }
            }
            if dst.is_empty() {
                let failures: Vec<_> = errors.into_iter().flatten().collect();
                self.empty_disjunction(v, &failures, &user_errors, source);
                return;
            }
            // Go frees the partial results of the steps before the last.
            if k > 0 {
                for p in &cross {
                    if let Value::Vertex(w) = p.value {
                        self.stat_free_tree(w);
                    }
                }
            }
            cross = dst;
        }
        let mut results: Vec<Disjunct> = cross
            .into_iter()
            .map(|p| Disjunct {
                value: p.value,
                mode: p.mode,
            })
            .collect();
        if let Some(reader) = self
            .store
            .v(v)
            .extra
            .as_ref()
            .and_then(|e| e.default_attempt)
            && Disjunct::unique_default(&results).is_none()
        {
            let path = self.path_string(&self.path_of(reader));
            let (msg, pos) = if results.len() == 1 {
                (
                    format!("ambiguous default elimination by referencing {path}"),
                    source,
                )
            } else {
                (
                    format!("cycle across unresolved disjunction referenced by {path}"),
                    Pos::NONE,
                )
            };
            let mut b = Bottom::new(ErrCode::Cycle, msg)
                .at(pos)
                .primary_if_placed()
                .at_all(&self.node_positions(reader));
            // Go validates the sole surviving node even after its value
            // becomes bottom. The first ordered bound adds its position.
            if let [only] = results.as_slice()
                && let Value::Vertex(w) = only.value
                && let Some((_, _, _, p)) = self.ordered_bounds(w).into_iter().flatten().next()
            {
                b = b.at(p);
            }
            self.store.vm(v).extra().failed_cycle = true;
            self.add_err(v, b.arc());
            return;
        }
        match results.len() {
            1 => {
                // Go: `if n.defaultMode == maybeDefault { n.defaultMode = cross[0].defaultMode }`,
                // the mode the enclosing cross product continues with for this disjunct.
                if left == DefaultMode::Maybe && self.store.v(v).is_disjunct {
                    self.store.vm(v).extra().own_mode = Some(results[0].mode);
                }
                let r = results.pop().map(|d| d.value);
                match r {
                    Some(Value::Vertex(x)) => {
                        let vx = self.store.vm(v);
                        vx.forward = Some(x);
                    }
                    Some(other) => self.meet(v, other, crate::ir::Pos::NONE, 0),
                    None => {}
                }
            }
            _ => {
                let vx = self.store.vm(v);
                vx.is_disjunction = true;
                vx.extra().disjuncts = results;
            }
        }
    }

    /// A disjunct vertex of `v`: `v`'s conjuncts with the terms in `choices` chosen, the
    /// `deferred` disjunctions left out, and `left` as the default mode so far.
    fn disjunct_vertex(
        &mut self,
        v: VertexId,
        choices: Vec<(DisjKey, u32)>,
        deferred: &[DisjKey],
        left: DefaultMode,
        attempt_only: bool,
    ) -> VertexId {
        let dv = self.store.new_vertex(self.store.v(v).label, Some(v));
        let conjuncts = self.store.v(v).conjuncts.clone();
        let at = self.store.v(v).arc_type;
        // The Go overlay inherits processRef evidence from the original node.
        let looked_up = self.store.v(v).extra.as_ref().is_some_and(|e| e.looked_up);
        let reads = self.store.v(v).deferred_reads().to_vec();
        let x = self.store.vm(dv);
        x.is_disjunct = true;
        x.arc_type = at;
        x.conjuncts = conjuncts;
        let ex = x.extra();
        ex.looked_up = looked_up;
        ex.deferred_reads = reads;
        ex.choices = choices;
        ex.deferred = deferred.to_vec();
        ex.left_mode = left;
        ex.attempt_only = attempt_only;
        self.stat_disjunct(v, dv);
        dv
    }

    /// Whether the nearest disjunct at or above `v` is only attempted (Go's `outerRunMode`).
    pub(super) fn outer_attempt_only(&self, v: VertexId) -> bool {
        let mut cur = Some(v);
        while let Some(c) = cur {
            let x = self.store.v(c);
            if x.is_disjunct {
                return x.extra.as_ref().is_some_and(|e| e.attempt_only);
            }
            cur = x.parent;
        }
        false
    }

    /// Go's `appendDisjunct`: adds `x` unless an equal result is there, whose default mode
    /// then becomes `Is` if `x`'s is.
    fn append_disjunct(&mut self, out: &mut Vec<Partial>, mut x: Partial) {
        for d in out.iter_mut() {
            let complete = self.comparable(&d.value) && self.comparable(&x.value);
            let same = if complete {
                self.same_value_mode(&d.value, &x.value, true)
            } else if let (Value::Vertex(a), Value::Vertex(b)) = (&d.value, &x.value) {
                self.equal_partial(*a, *b)
            } else {
                false
            };
            if same {
                // Go appendDisjunct keeps the open alternative, in either order.
                if complete && self.closed_disjunct(&d.value) && !self.closed_disjunct(&x.value) {
                    std::mem::swap(d, &mut x);
                }
                if x.mode == DefaultMode::Is {
                    d.mode = DefaultMode::Is;
                }
                // Go's `mergeCloseInfo` into the disjunct kept, and `freeDisjunct`.
                if let (Value::Vertex(a), Value::Vertex(b)) = (&d.value, &x.value) {
                    if !complete {
                        self.merge_close_info(*a, *b);
                    }
                    self.stat_merge_infos(*a, *b);
                    self.stat_free_tree(*b);
                }
                return;
            }
        }
        out.push(x);
    }

    /// Go's `equalPartialNode`: whether two disjuncts that are not finalized yet are equal so
    /// far. Their values so far are equal, they have the same fields, and the conjuncts still
    /// to evaluate are the same expressions (Go's `equalTasks`).
    fn equal_partial(&mut self, x: VertexId, y: VertexId) -> bool {
        let (x, y) = (self.store.deref(x), self.store.deref(y));
        if x == y {
            return true;
        }
        let (xs, ys) = (self.store.v(x), self.store.v(y));
        match (
            xs.status >= Status::Finalizing,
            ys.status >= Status::Finalizing,
        ) {
            (true, true) => return self.same_value(&Value::Vertex(x), &Value::Vertex(y)),
            (false, false) => {}
            _ => return false,
        }
        if xs.err.is_some()
            || ys.err.is_some()
            || xs.kind != ys.kind
            || xs.is_struct != ys.is_struct
            || xs.is_list != ys.is_list
            || xs.list_open != ys.list_open
            || xs.is_disjunction
            || ys.is_disjunction
            || xs.arcs.len() != ys.arcs.len()
            || !Self::same_let_labels(xs, ys)
            || xs.allowed().len() != ys.allowed().len()
        {
            return false;
        }
        // An unevaluated vertex: compare what Go would have inserted by now (its values
        // and the expressions still to evaluate), not how it was written.
        if xs.status == Status::Unprocessed || ys.status == Status::Unprocessed {
            if xs.status != ys.status {
                return false;
            }
            let (a, b) = (xs.conjuncts.clone(), ys.conjuncts.clone());
            let (px, py) = (self.inserted(a), self.inserted(b));
            return self.same_inserted(&px, &py);
        }
        let (ax, ay) = (xs.arcs.clone(), ys.arcs.clone());
        match (xs.scalar.clone(), ys.scalar.clone()) {
            (None, None) => {}
            (Some(a), Some(b)) => {
                if !self.same_value(&a, &b) {
                    return false;
                }
            }
            _ => return false,
        }
        // Go's `isEqualNodeValue`: the same bounds and checks.
        let cx = self.store.v(x).constraints().to_vec();
        let cy = self.store.v(y).constraints().to_vec();
        if cx.len() != cy.len()
            || !(cx.iter()).all(|(a, _)| cy.iter().any(|(b, _)| self.same_value(a, b)))
        {
            return false;
        }
        let mut cmp = Comparison {
            pattern: true,
            ..Comparison::default()
        };
        if !self.equal_patterns(x, y, &mut cmp) {
            return false;
        }
        for a in ax {
            // By label only, like Go: an optional and a required field compare equal so far.
            let la = self.store.v(a).label;
            let Some(b) = ay.iter().copied().find(|&b| self.store.v(b).label == la) else {
                return false;
            };
            if !self.equal_partial(a, b) {
                return false;
            }
        }
        true
    }

    /// Go's view of an unevaluated vertex in `equalPartialNode`: the literal values
    /// inserted at once and the expressions scheduled as tasks (`equalTasks` compares those
    /// by expression only).
    fn inserted(&mut self, conjuncts: Vec<Conjunct>) -> Inserted {
        let mut r = Inserted {
            kind: Kind::TOP,
            has_top: false,
            scalars: Vec::new(),
            checks: Vec::new(),
            tasks: Vec::new(),
            fields: crate::hash::FxMap::default(),
        };
        let mut operands = Vec::new();
        for c in conjuncts {
            match c.expr {
                ConjExpr::Expr(e) => {
                    self.and_operands(e, &mut operands);
                    for e in operands.drain(..) {
                        match self.prog.ir(e).clone() {
                            Ir::Top => r.has_top = true,
                            Ir::Bottom(_) => r.kind = Kind::BOTTOM,
                            Ir::Struct(s) => {
                                if !self.prog.strukt(s).has_embed() {
                                    r.kind = r.kind & Kind::STRUCT;
                                }
                                // initArcs merges repeated labels, including
                                // fields from separate struct conjuncts.
                                for decl in &self.prog.strukt(s).decls {
                                    if let Decl::Field { label, arc, value } = *decl {
                                        let (at, terms) = r
                                            .fields
                                            .entry(label)
                                            .or_insert_with(|| (arc, Vec::new()));
                                        *at = at.unify(arc);
                                        terms.push(Conjunct {
                                            expr: ConjExpr::Expr(value),
                                            ..c
                                        });
                                    }
                                }
                                r.tasks.push((0, e.0));
                            }
                            Ir::Basic(k) => r.kind = r.kind & k,
                            Ir::Null | Ir::Bool(_) | Ir::Num(_) | Ir::Str(_) | Ir::Bytes(_) => {
                                let val = self.eval_expr(e, c.env);
                                r.kind = r.kind & val.scalar_kind();
                                r.scalars.push(val);
                            }
                            Ir::Bound { x, .. } if !self.is_task_expr(x) => {
                                let val = self.eval_expr(e, c.env);
                                r.checks.push(val);
                            }
                            _ => r.tasks.push((0, e.0)),
                        }
                    }
                }
                ConjExpr::Value(Value::Vertex(w), _) => {
                    r.tasks.push((1, w.0));
                }
                ConjExpr::Value(val, _) => {
                    r.kind = r.kind & val.scalar_kind();
                    r.scalars.push(val);
                }
            }
        }
        r.tasks.sort_unstable();
        r.tasks.dedup();
        r
    }

    /// Whether an expression is evaluated (Go schedules it as a task) rather than a literal.
    fn is_task_expr(&self, e: crate::ir::ExprId) -> bool {
        !matches!(
            self.prog.ir(e),
            Ir::Top
                | Ir::Null
                | Ir::Bool(_)
                | Ir::Num(_)
                | Ir::Str(_)
                | Ir::Bytes(_)
                | Ir::Basic(_)
        )
    }

    fn same_inserted(&mut self, x: &Inserted, y: &Inserted) -> bool {
        if x.kind != y.kind
            || x.has_top != y.has_top
            || x.tasks != y.tasks
            || x.checks.len() != y.checks.len()
        {
            return false;
        }
        // Each side's literals unify to one scalar in Go; equal literals are one value.
        let all_same = |e: &mut Self, a: &[Value], b: &[Value]| {
            a.iter().all(|p| b.iter().any(|q| e.same_value(p, q)))
        };
        if !all_same(self, &x.scalars, &y.scalars) || !all_same(self, &y.scalars, &x.scalars) {
            return false;
        }
        x.checks
            .iter()
            .zip(&y.checks)
            .all(|(a, b)| self.same_value(a, b))
    }

    /// Initialize arcs before making overlays. A failed member prevents the
    /// disjunction from running. Optional fields can still be absent.
    pub(crate) fn init_arcs(&mut self, v: VertexId) -> bool {
        let mut pending = self.store.v(v).arcs.clone();
        pending.reverse();
        let mut scheduled = Vec::new();
        while let Some(a) = pending.pop() {
            self.schedule_arc(a);
            let x = self.store.v(a);
            if x.extra.as_ref().is_some_and(|e| e.scheduled.is_some()) {
                scheduled.push(a);
            }
            if x.err.as_ref().is_some_and(|e| !e.is_incomplete()) {
                if x.arc_type == ArcType::Member {
                    return false;
                }
            } else {
                pending.extend(x.arcs.iter().rev().copied());
            }
        }
        // Only a successful initArcs leads to cloneScheduler. The overlays
        // replay the conjuncts, so their original tasks are now defunct.
        for a in scheduled {
            self.retire_arc_tasks(a);
        }
        true
    }

    /// Whether `x` is complete (Go's `finalized`): otherwise it is a partial disjunct, which
    /// Go compares with `equalPartialNode`.
    fn comparable(&self, x: &Value) -> bool {
        let Value::Vertex(w) = x else { return true };
        let w = self.store.deref(*w);
        self.store.v(w).status >= Status::Finalizing
    }

    /// All terms of a disjunction failed.
    fn empty_disjunction(
        &mut self,
        v: VertexId,
        others: &[Arc<Bottom>],
        user: &[Arc<Bottom>],
        source: Pos,
    ) {
        let mut b = self.disjunct_error(v, others, user, source);
        // Go's appendToList drops errors shared with the enclosing node.
        // Our overlays replay the conjuncts, so compare the complete errors
        // (including paths and positions) after computing the branch count.
        if !b.children.is_empty()
            && let Some(parent) = &self.store.v(v).err
        {
            let inherited = flatten(parent);
            Arc::make_mut(&mut b)
                .children
                .retain(|e| !inherited.contains(e));
        }
        // The alternatives have already collected their field errors.
        // Revisiting the original arcs must not add another alternative.
        self.store.vm(v).extra().empty_disjunction = true;
        // Only failed branches reach this point. Their cycle errors remain
        // failures on the enclosing disjunction, even after deduplication.
        if b.code == ErrCode::Cycle {
            self.store.vm(v).extra().failed_cycle = true;
        }
        // The disjuncts inherited the error of a task that failed on `v` and failed with it
        // alone: Go's `CombineErrors` of two bottoms sharing that error is the one-element
        // list of it.
        if let Some(e) = self.store.v(v).err.clone()
            && e.msg == b.msg
            && e.pos == b.pos
            && e.children.is_empty()
            && b.children.is_empty()
        {
            self.store.vm(v).err = Some(e.listed().arc());
            return;
        }
        self.add_err(v, b);
    }

    /// Go's isFixedLengthList. An ellipsis cannot extend a list with a fixed length.
    pub(crate) fn fixed_length_list(v: &crate::store::Vertex) -> bool {
        v.is_list && (!v.list_open || v.extra.as_ref().is_some_and(|e| e.list_len.is_some()))
    }

    fn closed_disjunct(&self, value: &Value) -> bool {
        let Value::Vertex(w) = value else {
            return false;
        };
        self.closed_vertex(self.store.deref(*w))
    }

    pub(crate) fn closed_vertex(&self, w: VertexId) -> bool {
        let v = self.store.v(w);
        let closed = v.closed_recursive
            || v.allowed()
                .iter()
                .any(|a| !a.open && self.groups.active(a.group));
        if v.is_list {
            v.extra.as_ref().is_some_and(|e| e.list_len.is_some()) || (!v.list_open && closed)
        } else {
            v.is_struct && closed
        }
    }

    /// Equality of evaluated values, including non-concrete ones (for deduplication).
    pub(super) fn same_value(&mut self, a: &Value, b: &Value) -> bool {
        self.same_value_mode(a, b, false)
    }

    fn same_value_mode(&mut self, a: &Value, b: &Value, ignore_closedness: bool) -> bool {
        self.equal_structural(
            a,
            b,
            &mut Comparison {
                disjunction: ignore_closedness,
                ..Comparison::default()
            },
        )
    }

    /// Go's Equal with `CheckStructural`. Compare the values before any default is applied.
    fn equal_structural(&mut self, a: &Value, b: &Value, cmp: &mut Comparison) -> bool {
        match (a, b) {
            (Value::Vertex(x), Value::Vertex(y)) => {
                if self.store.v(*x).arc_type != self.store.v(*y).arc_type {
                    return false;
                }
                let pair = (self.store.deref(*x), self.store.deref(*y));
                if pair.0 == pair.1 {
                    return true;
                }
                // A reference within a pattern can lead back to its containing definition.
                if cmp.pattern && pair != (*x, *y) {
                    return false;
                }
                if cmp.ancestors.contains(&pair) {
                    return !cmp.pattern;
                }
                cmp.ancestors.push(pair);
                let same = crate::engine::grow_stack(|| self.equal_vertices(pair.0, pair.1, cmp));
                cmp.ancestors.pop();
                same
            }
            (Value::Top, Value::Top) | (Value::Bottom(_), Value::Bottom(_)) => true,
            (Value::Basic(x), Value::Basic(y)) => x == y,
            (Value::Bound(op, x, ..), Value::Bound(other, y, ..)) => {
                op == other && self.equal_structural(x, y, cmp)
            }
            (Value::Validator(x), Value::Validator(y)) => {
                Arc::ptr_eq(x, y)
                    || (x.func == y.func
                        && x.args.len() == y.args.len()
                        && x.args
                            .iter()
                            .zip(&y.args)
                            .all(|(a, b)| self.equal_structural(a, b, cmp)))
            }
            (Value::Fn(x), Value::Fn(y)) => self.equal_func_values(x, y),
            _ => crate::value::scalar_eq(a, b),
        }
    }

    // Go stores let declarations alongside fields. Their labels include
    // the declaration ID, independent of the order of the fields.
    fn same_let_labels(a: &crate::store::Vertex, b: &crate::store::Vertex) -> bool {
        a.let_arcs().len() == b.let_arcs().len()
            && a.let_arcs()
                .iter()
                .all(|l| b.let_arcs().iter().any(|r| r.id == l.id))
    }

    fn equal_vertices(&mut self, x: VertexId, y: VertexId, cmp: &mut Comparison) -> bool {
        let (a, b) = (self.store.v(x), self.store.v(y));
        if a.kind != b.kind
            || a.is_list != b.is_list
            || (cmp.disjunction && Self::fixed_length_list(a) != Self::fixed_length_list(b))
            || a.is_struct != b.is_struct
            || a.is_disjunction != b.is_disjunction
            || !Self::same_let_labels(a, b)
        {
            return false;
        }
        if !cmp.disjunction
            && self.closed_disjunct(&Value::Vertex(x)) != self.closed_disjunct(&Value::Vertex(y))
        {
            return false;
        }
        if a.err.is_some() || b.err.is_some() {
            return a.err.is_some() && b.err.is_some();
        }
        if a.is_disjunction {
            let (p, q) = (a.disjuncts().to_vec(), b.disjuncts().to_vec());
            return p.len() == q.len()
                && p.iter()
                    .zip(&q)
                    .all(|(p, q)| self.equal_structural(&p.value, &q.value, cmp));
        }
        let (cx, cy) = (a.constraints().to_vec(), b.constraints().to_vec());
        if a.scalar.is_none()
            && (cx.len() != cy.len()
                || !cx
                    .iter()
                    .zip(&cy)
                    .all(|((p, _), (q, _))| self.equal_structural(p, q, cmp)))
        {
            return false;
        }

        // Include optional, required, hidden and definition fields. Declaration order is irrelevant.
        for (lhs, rhs) in [(x, y), (y, x)] {
            for field in self.store.v(lhs).arcs.clone() {
                let arc = self.store.v(field);
                if arc.arc_type == ArcType::NotPresent {
                    continue;
                }
                let label = arc.label;
                let other = self
                    .store
                    .arc(rhs, label)
                    .filter(|v| self.store.v(*v).arc_type != ArcType::NotPresent);
                if let Some(other) = other {
                    if lhs == x {
                        // Compare finalized alternatives as they stand. Validator arguments
                        // can still contain unevaluated fields (Go's equalVertex).
                        if !cmp.disjunction {
                            self.expand(field);
                            self.expand(other);
                        }
                        if !self.equal_structural(&Value::Vertex(field), &Value::Vertex(other), cmp)
                        {
                            return false;
                        }
                    }
                } else if !cmp.disjunction
                    || arc.arc_type != ArcType::Optional
                    || !self.fault(field).is_some_and(|(_, b)| {
                        matches!(b.code, ErrCode::Eval | ErrCode::User | ErrCode::LegacyUser)
                    })
                    || self.allows(rhs, label)
                {
                    return false;
                }
            }
        }
        let (a, b) = (self.store.v(x), self.store.v(y));
        match (a.scalar.clone(), b.scalar.clone()) {
            (Some(p), Some(q)) => return self.equal_structural(&p, &q, cmp),
            (Some(_), None) | (None, Some(_)) => return false,
            _ => {}
        }
        let old = std::mem::replace(&mut cmp.pattern, true);
        let same = self.equal_patterns(x, y, cmp);
        cmp.pattern = old;
        same
    }

    /// Go's insertConstraint groups declarations by evaluated filter, in
    /// order of first occurrence. Keep the original indices for closedness.
    fn pattern_groups(&mut self, v: VertexId) -> Vec<PatternGroup> {
        let mut groups: Vec<PatternGroup> = Vec::new();
        let patterns = self
            .store
            .v(v)
            .checks()
            .into_iter()
            .flat_map(crate::store::Validation::ordered_patterns)
            .collect::<Vec<_>>();
        for (filter, expr, env, _) in patterns {
            let filter = match filter {
                PatternFilter::Field(e) => self.eval_expr(e, env),
                PatternFilter::List(start) => Value::Bound(
                    BoundOp::Ge,
                    Arc::new(Value::int(i64::from(start))),
                    crate::ir::Pos::NONE,
                ),
            };
            if let Some(group) = groups
                .iter_mut()
                .find(|g| self.same_value(&g.filter, &filter))
            {
                if !group
                    .terms
                    .iter()
                    .any(|&(x, e)| x == expr && self.env_equal(e, env))
                {
                    group.terms.push((expr, env));
                }
            } else {
                groups.push(PatternGroup {
                    filter,
                    terms: vec![(expr, env)],
                });
            }
        }
        groups
    }

    fn pattern_constraint(&mut self, terms: &[(Option<ExprId>, EnvId)]) -> VertexId {
        let (expr, env) = terms[0];
        let v = self.temp_vertex(self.pattern_expr(expr), env);
        for &(e, env) in &terms[1..] {
            let expr = self.pattern_expr(e);
            self.store.vm(v).conjuncts.push(Conjunct {
                expr,
                env,
                close: crate::store::CloseCtx::default(),
            });
        }
        self.finalize(v);
        v
    }

    pub(crate) fn pattern_expr(&self, value: Option<ExprId>) -> ConjExpr {
        value.map_or_else(|| ConjExpr::value(Value::Top), |e| self.literal_expr(e))
    }

    fn equal_patterns(&mut self, x: VertexId, y: VertexId, cmp: &mut Comparison) -> bool {
        if cmp.disjunction && Self::fixed_length_list(self.store.v(x)) {
            return true;
        }
        let (lhs, rhs) = (self.pattern_groups(x), self.pattern_groups(y));
        if lhs.len() != rhs.len() {
            return false;
        }
        for (p, q) in lhs.into_iter().zip(rhs) {
            if !self.equal_structural(&p.filter, &q.filter, cmp) {
                return false;
            }
            if p.terms == q.terms {
                continue;
            }
            let a = self.pattern_constraint(&p.terms);
            let b = self.pattern_constraint(&q.terms);
            if !self.equal_structural(&Value::Vertex(a), &Value::Vertex(b), cmp) {
                return false;
            }
        }
        true
    }

    /// The first error other than a reference cycle in `v` or its member and required
    /// fields, recursively: it eliminates a disjunct (Go's `getErrorAll`). An incomplete
    /// error counts, since a disjunct is evaluated to the end (`{b: y + 1} | {c: 1}`).
    pub(crate) fn hard_error(&self, v: VertexId) -> Option<Arc<Bottom>> {
        self.hard_error_of(v, false)
    }

    /// [`Self::hard_error`], leaving out the error of `v` itself where closedness gave it
    /// (`not_allowed`): Go's parent marks the field only after evaluating it.
    fn hard_error_of(&self, v: VertexId, not_allowed: bool) -> Option<Arc<Bottom>> {
        let v = self.store.deref(v);
        let x = self.store.v(v);
        if let Some(e) = &x.err
            && (e.code != ErrCode::Cycle || x.failed_cycle())
            && !not_allowed
        {
            // An error keeps the path of the field it is in (Go's `errNode`).
            if e.path.is_some() {
                return Some(e.clone());
            }
            let mut e = (**e).clone();
            e.path = Some(self.path_of(v));
            return Some(e.arc());
        }
        if x.status != Status::Final && x.status != Status::Finalizing {
            return None;
        }
        if let Some((_, child)) = x.extra.as_ref().and_then(|e| e.child_err.as_ref())
            && !child.close_check
        {
            return Some(child.clone());
        }
        let close_errs = x.checks().map_or_default(|e| e.close_errs.as_slice());
        // Go's `completeAllArcs`: the first error of a field, before `checkTypos` marks the
        // fields closedness does not allow.
        // A fatal error is the vertex's error (`AddChildError` sets the `BaseValue`) and
        // fails the disjunct, so the fields after it are not evaluated (`failsDisjunct`);
        // an incomplete one only joins `ChildErrors`, reported if nothing else is.
        let (mut fatal, mut incomplete) = (None, None);
        let mut evaluated = x.arcs.as_slice();
        for (i, &a) in x.arcs.iter().enumerate() {
            if self.store.v(a).arc_type > ArcType::Required {
                continue;
            }
            let not_allowed = close_errs.iter().any(|(c, _)| *c == a);
            match self.hard_error_of(a, not_allowed) {
                Some(e) if !e.is_incomplete() => {
                    fatal = Some(e);
                    evaluated = &x.arcs[..=i];
                    break;
                }
                Some(e) => {
                    // AddChildError keeps an incomplete error on its immediate parent.
                    // getErrorAll only inspects deeper errors through active children.
                    let child = self.store.v(self.store.deref(a));
                    if child.status != Status::Final || child.err.is_some() {
                        incomplete.get_or_insert(e);
                    }
                }
                None => {}
            }
        }
        // `checkTypos` then joins the errors of the fields evaluated so far that closedness
        // does not allow into one, which replaces an error from closedness.
        if close_errs.is_empty() || fatal.as_ref().is_some_and(|e| !e.close_check) {
            return fatal.or(incomplete);
        }
        let mut errs = close_errs
            .iter()
            .filter(|(a, _)| {
                self.store.v(*a).arc_type <= ArcType::Required && evaluated.contains(a)
            })
            .map(|(a, b)| {
                let mut b = (**b).clone();
                b.path = Some(self.path_of(*a));
                b
            });
        let Some(mut list) = errs.next() else {
            return fatal.or(incomplete);
        };
        list.children.extend(errs.map(Bottom::arc));
        Some(list.arc())
    }

    /// The error of a disjunction none of whose disjuncts survived (Go's `collectErrors` and
    /// `disjunctError`): user errors (`error()`) take precedence, the others then only lend
    /// their positions; a single remaining error is reported as is.
    fn disjunct_error(
        &self,
        v: VertexId,
        others: &[Arc<Bottom>],
        user: &[Arc<Bottom>],
        source: Pos,
    ) -> Arc<Bottom> {
        let code = others.iter().map(|e| e.code).max().unwrap_or(ErrCode::Eval);
        let mut disjuncts = self.select_errors(v, others);
        let mut pos = Vec::new();
        if !user.is_empty() {
            pos = std::mem::replace(&mut disjuncts, self.select_errors(v, user));
        }
        if disjuncts.is_empty() {
            return Bottom::new(code, "empty disjunction").arc();
        }
        self.sanitize(v, &mut disjuncts);
        let extra = pos.first().map_or_default(|e| input_positions(e));
        if let [only] = disjuncts.as_slice() {
            let mut b = (**only).clone();
            // collectErrors creates a new bottom even for a single
            // message. The failed alternative owns any closedness check.
            b.code = code;
            b.close_check = false;
            b.clear_lookup_node();
            return b.at_all(&extra).arc();
        }
        let mut b = Bottom::new(
            code,
            format!("{} errors in empty disjunction:", disjuncts.len()),
        )
        .at(source)
        .primary_if_placed()
        .at_all(&extra);
        b.children = disjuncts;
        b.arc()
    }

    /// The errors of failed disjuncts worth reporting (Go's `selectErrors`): all of a few;
    /// of more, only those adding a position or, at a shared position, a message.
    fn select_errors(&self, v: VertexId, a: &[Arc<Bottom>]) -> Vec<Arc<Bottom>> {
        let mut errs: Vec<Arc<Bottom>> = Vec::new();
        let append = |errs: &mut Vec<Arc<Bottom>>, b: &Arc<Bottom>| {
            for e in flatten(b) {
                if !errs.iter().any(|x| Arc::ptr_eq(x, &e)) {
                    errs.push(e);
                }
            }
        };
        if a.len() <= 2 {
            for b in a {
                append(&mut errs, b);
            }
            return errs;
        }
        // Go keeps the errors from the first incomplete one on, if there is one.
        let first = a.iter().position(|b| b.is_incomplete()).unwrap_or(0);
        let mut seen: Vec<(Option<Pos>, String)> = Vec::new();
        for b in &a[first..] {
            let list = flatten(b);
            let msg = if list.len() == 1 {
                self.render(v, &list[0])
            } else {
                String::new()
            };
            let mut add = |p: Option<Pos>| {
                if (p.is_none() || seen.iter().any(|(q, _)| *q == p))
                    && (msg.is_empty() || seen.iter().any(|(q, m)| *q == p && *m == msg))
                {
                    return false;
                }
                seen.push((p, msg.clone()));
                append(&mut errs, b);
                true
            };
            if add(position(&list[0])) {
                continue;
            }
            for p in input_positions(&list[0]) {
                if add(Some(p)) {
                    break;
                }
            }
        }
        errs
    }

    fn sanitize(&self, v: VertexId, errs: &mut Vec<Arc<Bottom>>) {
        let path = self.path_of(v);
        crate::sanitize(
            errs,
            |e| {
                let pos = position(e).map(|p| {
                    let name = self.file_names.get(&p.file).map_or("", String::as_str);
                    (
                        !std::path::Path::new(name).is_absolute(),
                        name,
                        p.offset,
                        p.file,
                    )
                });
                let names: Vec<_> = e
                    .path
                    .as_deref()
                    .unwrap_or(&path)
                    .iter()
                    .map(|l| l.selector(&self.int))
                    .collect();
                (pos, names)
            },
            |e| &e.msg,
        );
    }

    /// An error as Go's `Error()` renders it: `path: message`, the path being that of the
    /// disjunction unless the error has its own.
    fn render(&self, v: VertexId, e: &Bottom) -> String {
        let path = match &e.path {
            Some(p) => self.path_string(p),
            None => self.path_string(&self.path_of(v)),
        };
        if path.is_empty() {
            e.msg.clone()
        } else {
            format!("{path}: {}", e.msg)
        }
    }
}

/// The errors an error stands for: itself, then those it lists (Go's `errors.Errors`).
fn flatten(b: &Arc<Bottom>) -> Vec<Arc<Bottom>> {
    if b.children.is_empty() {
        return vec![b.clone()];
    }
    let mut head = (**b).clone();
    head.children = Vec::new();
    let mut out = vec![head.arc()];
    for c in &b.children {
        out.extend(flatten(c));
    }
    out
}

/// Go's `Position()`: the primary position, if any.
fn position(b: &Bottom) -> Option<Pos> {
    if b.primary {
        b.pos.first().copied()
    } else {
        None
    }
}

/// Go's `InputPositions()`: the positions other than the primary one.
fn input_positions(b: &Bottom) -> Vec<Pos> {
    b.pos[usize::from(b.primary && !b.primary_is_input && !b.pos.is_empty())..].to_vec()
}
