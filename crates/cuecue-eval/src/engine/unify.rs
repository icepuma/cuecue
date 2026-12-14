//! Expansion: processing the conjuncts of a vertex (unification).

mod transfer;

use std::collections::BTreeMap;
use std::sync::Arc;

use super::expr::ReadMode;
use crate::engine::Engine;
use crate::engine::sched::Task;
use crate::error::{Bottom, ErrCode, combine};
use crate::ir::{BoundOp, Comprehension, ExprId, Ir, Pos, StructId};
use crate::kind::Kind;
use crate::label::Label;
use crate::store::{
    CloseCtx, ConjExpr, Conjunct, CycleType, DisjKey, EnvId, GroupId, RefScope, Status, VertexId,
};
use crate::value::{Validator, Value};

/// A disjunction found while expanding.
#[derive(Clone, Debug)]
pub(crate) struct Disj {
    pub(crate) key: DisjKey,
    pub(crate) terms: Vec<(Conjunct, bool)>,
    pub(crate) has_defaults: bool,
}

/// Work that could not be done yet.
#[derive(Clone, Debug)]
pub(crate) enum Pending {
    Conj(Conjunct),
    /// Retain the prefix until the list retries or its error becomes final.
    List {
        literal: Conjunct,
        prefix: Vec<Conjunct>,
    },
    /// A concrete operand yielded on a running scheduler.
    Operand {
        target: VertexId,
        e: ExprId,
        env: EnvId,
        close: CloseCtx,
    },
    Dynamic {
        sid: StructId,
        idx: usize,
        env: EnvId,
        close: CloseCtx,
    },
    Comp {
        comp: Box<Comprehension>,
        env: EnvId,
        close: CloseCtx,
    },
}

/// A suspended scheduler and the reads that can make its tasks ready.
#[derive(Clone, Debug)]
pub(crate) struct CycleWait {
    pub(super) reads: Vec<(VertexId, Option<Label>)>,
    ctx: Box<NodeCtx>,
}

/// Go's pushDownDeps tracks valueKnown and fieldConjunctsKnown independently.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CompOutput {
    pub field_conjuncts: bool,
    pub reserved: bool,
    pub value: bool,
}

/// Per-expansion state.
#[derive(Clone, Debug)]
pub(crate) struct NodeCtx {
    pub(crate) v: VertexId,
    /// Work that could not complete, with its error and whether it failed for good (it
    /// read nothing that was still being evaluated: Go's task fails rather than waits).
    pub(crate) pending: Vec<(Pending, Arc<Bottom>, bool)>,
    pub(super) comps: std::collections::VecDeque<(Pending, CompOutput)>,
    pub(crate) disjunctions: Vec<Disj>,
    pub(super) disjunction_source: Pos,
    pub(super) alternatives_evaluated: bool,
    /// Readers that already supplied a scalar but still have constraints
    /// blocked on this vertex (Go's scalarKnown before allTasksCompleted).
    waiting_scalars: Vec<NodeCtx>,
    /// An operand that yielded on a field still under evaluation.
    pub(super) operand_waits: Vec<(VertexId, Pos, ReadMode)>,
    /// Waits created before the selected term belong to the outer scheduler.
    inherited_waits: usize,
    /// Disjunction tasks waiting for this node's disjunction to start.
    pub(super) waiting_disjunctions: Vec<(NodeCtx, Pos, ReadMode)>,
    /// The selector and reference history of a resolver evaluating its operand.
    pub(super) resolver: Option<(ExprId, crate::store::RefId)>,
    /// Anonymous conjunctions inherit the reference chain. Inline lists
    /// also inherit its cycle state (Go ListLit.evaluate).
    pub(super) expr_refs: crate::store::RefId,
    pub(super) expr_cycle: CycleType,
    /// Struct scopes that admit declarations beside legacy embeddings.
    pub(super) legacy: BTreeMap<u32, super::fields::LegacyScope>,
    /// Vertices already unified in, with the closedness context of the first time. A vertex
    /// is unified in once (Go's `arcMap`); met again, only its closedness applies (`aliases`).
    seen: Vec<(VertexId, CloseCtx)>,
    /// `(new, old)`: a vertex seen again under group `new` was unified only under `old`; what
    /// `old` allows is copied to `new` once the node settles.
    aliases: Vec<(GroupId, GroupId)>,
    /// A pending field can acquire a value after its siblings already
    /// matched the patterns. Track the next pattern per arc.
    applied_patterns: Vec<usize>,
    pub(crate) progress: u64,
    /// The comprehension firing being yielded (Go's `CompID`), or 0.
    pub(crate) comp: u32,
    /// The expression whose value is being added, to key value disjunctions stably.
    origin: Option<ExprId>,
    /// How often each disjunction expression was met (for [`DisjKey::Expr`]).
    occurrences: Vec<(ExprId, u32)>,
    /// A conjunct is in a structural cycle (Go's `hasAnyCyclicConjunct`).
    cyclic: bool,
    /// A conjunct with no cycle or an optional one was added (Go's `hasNonCyclic`).
    noncyclic: bool,
    /// The depth of the vertex in the tree (Go's `nodeContext.depth`).
    depth: u32,
    /// The vertex shared instead of unified in (Go's `isShared`, see `share.rs`).
    pub(crate) share: Option<VertexId>,
    pub(super) closed_before_share: bool,
    /// The references held while sharing, unified in if sharing ends: `(vertex, closedness,
    /// position)`.
    pub(crate) shared: Vec<(VertexId, CloseCtx, Pos, Vec<VertexId>)>,
    /// A conjunct ruled sharing out (Go's `noSharing`).
    pub(crate) no_share: bool,
    /// Scheduled tasks not yet run, in order (see `sched.rs`).
    pub(crate) queue: std::collections::VecDeque<Task>,
    /// The terms of disjunctions this disjunct chose, added once the other conjuncts are in
    /// (Go evaluates the disjuncts after the rest of the node).
    /// Keep the source expression and the number of newer choices.
    terms: std::collections::VecDeque<(ExprId, EnvId, CloseCtx, ExprId, usize)>,
    /// Live source, number of conjuncts copied, placement and intervening parents.
    pub(crate) embeds: Vec<(VertexId, usize, CloseCtx, Vec<VertexId>)>,
    /// A `_` (or a validator of any kind) was unified in (Go's `nodeContext.hasTop`).
    pub(super) has_top: bool,
    /// validateValue has already selected the base value for a field-set read.
    pub(super) base_known: bool,
    /// A reference to an ancestor was met (Go's `hasAncestorCycle`).
    ancestor_cycle: bool,
    /// A conjunct not reached through a cycle gave the vertex a value of its own (Go's
    /// `hasNonCycle`): references to ancestors are then unified rather than a structural
    /// cycle (`a: b: {v: a.b & 1}` is a conflict).
    has_non_cycle: bool,
    /// References to ancestors parked until such a conjunct shows up (Go's
    /// `cyclicConjuncts`).
    cyclic_conjuncts: Vec<(VertexId, CloseCtx, Pos)>,
    /// Calls that depend on a reference need independent evidence to run.
    cyclic_calls: Vec<Task>,
    /// What Go's node context records for its statistics (see `stats.rs`).
    pub(crate) stat: crate::engine::stats::NodeStats,
}

impl NodeCtx {
    /// A single resolver or disjunction is the common case. Allocate space
    /// for the first task on demand and let larger queues grow normally.
    pub(super) fn queue_task(&mut self, task: Task) {
        if self.queue.is_empty() {
            self.queue.reserve_exact(1);
        }
        self.queue.push_back(task);
    }

    fn schedule_disjunction(&mut self, d: Disj) {
        if self.disjunctions.is_empty() {
            self.queue_task(Task::Disjunctions);
        }
        self.disjunctions.push(d);
    }

    pub(crate) fn new(v: VertexId) -> NodeCtx {
        NodeCtx {
            v,
            pending: Vec::new(),
            comps: std::collections::VecDeque::new(),
            disjunctions: Vec::new(),
            disjunction_source: Pos::NONE,
            alternatives_evaluated: false,
            waiting_scalars: Vec::new(),
            waiting_disjunctions: Vec::new(),
            operand_waits: Vec::new(),
            inherited_waits: 0,
            resolver: None,
            expr_refs: crate::store::RefId(0),
            expr_cycle: CycleType::No,
            seen: Vec::new(),
            aliases: Vec::new(),
            legacy: BTreeMap::new(),
            comp: 0,
            applied_patterns: Vec::new(),
            progress: 0,
            origin: None,
            occurrences: Vec::new(),
            cyclic: false,
            noncyclic: false,
            depth: 0,
            share: None,
            closed_before_share: false,
            shared: Vec::new(),
            no_share: false,
            queue: std::collections::VecDeque::new(),
            terms: std::collections::VecDeque::new(),
            embeds: Vec::new(),
            has_top: false,
            base_known: false,
            ancestor_cycle: false,
            has_non_cycle: false,
            cyclic_conjuncts: Vec::new(),
            cyclic_calls: Vec::new(),
            stat: crate::engine::stats::NodeStats::new(true),
        }
    }

    // A blocked guard does not require the other reserved fields to
    // run. Cycles and non-comprehension tasks need the full retry loop.
    pub(super) fn only_pending_guards(&self) -> bool {
        self.pending.iter().all(|(task, err, _)| {
            matches!(task, Pending::Comp { .. }) && err.code == ErrCode::Incomplete
        })
    }

    pub(super) fn can_defer_comps(&self, mode: Option<ReadMode>) -> bool {
        !self.comps.is_empty()
            && match mode {
                Some(ReadMode::Selector) => {
                    self.only_pending_guards()
                        && self.comps.iter().all(|(_, output)| !output.field_conjuncts)
                }
                Some(ReadMode::Scalar | ReadMode::ErrorArgument) => {
                    self.pending.is_empty() && self.comps.iter().all(|(_, output)| !output.value)
                }
                _ => false,
            }
    }

    fn only_cyclic(&self) -> bool {
        (self.ancestor_cycle && !self.has_non_cycle) || (self.cyclic && !self.noncyclic)
    }

    /// Go's `markCyclic` (`ancestor`) and `markCyclicPath`: the conjunct is cyclic; it waits
    /// for a conjunct of the vertex with a value of its own.
    fn mark_cyclic(
        &mut self,
        w: VertexId,
        mut close: CloseCtx,
        pos: Pos,
        ancestor: bool,
    ) -> Option<CloseCtx> {
        close.cycle = CycleType::Cyclic;
        self.cyclic = true;
        if ancestor {
            self.ancestor_cycle = true;
        }
        if !self.has_non_cycle && (ancestor || !self.noncyclic) {
            self.cyclic_conjuncts.push((w, close, pos));
            return None;
        }
        Some(close)
    }

    /// Go's `markNonCyclic`.
    pub(crate) fn mark_non_cyclic(&mut self, close: CloseCtx) {
        if close.cycle <= crate::store::CycleType::Optional {
            self.noncyclic = true;
        }
    }

    /// Go's `overrideCyclicConjuncts` schedules the parked references
    /// before the new value adds its fields. This order determines which
    /// reference first initializes a shared target in a nested field.
    fn update_cyclic_status(&mut self, engine: &mut Engine, close: CloseCtx) {
        if close.is_cyclic() {
            return;
        }
        self.has_non_cycle = true;
        for (w, close, pos) in std::mem::take(&mut self.cyclic_conjuncts) {
            engine.add_vertex(self, w, close, pos, false);
        }
        self.queue.extend(self.cyclic_calls.drain(..));
    }
}

impl Engine {
    /// Processes all conjuncts of `v` (see module docs of `engine`).
    pub(crate) fn expand(&mut self, v: VertexId) {
        self.expand_to(v, None);
    }

    pub(super) fn expand_to(&mut self, v: VertexId, mode: Option<ReadMode>) {
        // Each evaluation runs its tasks in its own mode: what a lookup ran ahead
        // (`attemptOnly`) ends at the vertices it looked in.
        // A builtin argument first runs its referenced node in attemptOnly.
        // Nested calls within the same expression retain the caller's mode.
        let attempt = std::mem::replace(
            &mut self.attempt_only,
            matches!(mode, Some(ReadMode::FieldSet | ReadMode::DynamicKey)),
        );
        // Forcing a vertex's waiting tasks concerns their own lookups, not those of the
        // vertices they evaluate.
        let unblocking = self.unblocking.take();
        // Go's `CycleInfo.Refs` travel with conjuncts: a field evaluated on demand starts with
        // its own, only inline values continue the chain of the conjunct that made them.
        let fresh = !self.store.v(v).in_temp && !self.store.v(v).is_disjunct;
        let outer = if fresh {
            std::mem::take(&mut self.copying)
        } else {
            Vec::new()
        };
        let start = self.blocked_reads.len();
        let retain = matches!(mode, Some(ReadMode::Selector | ReadMode::Concrete))
            && self.store.v(v).status == Status::Unprocessed;
        crate::engine::grow_stack(|| self.expand_inner(v, mode));
        if retain && crate::store::Disjunct::unique_default(self.store.v(v).disjuncts()).is_some() {
            self.stat_retain_choice(v);
            if self.store.v(v).status == Status::Expanded {
                self.finalize(v);
            }
        }
        let target = self.store.deref(v);
        let x = self.store.v(target);
        if self.depth == 0 || x.err.as_ref().is_none_or(|e| e.code != ErrCode::Cycle) {
            self.blocked_reads.truncate(start);
        } else if self.blocked_reads.len() == start
            && let Some(reads) = self.cycle_waits.get(&target)
        {
            // A cached cycle blocks its caller on the same reads.
            self.blocked_reads.extend_from_slice(&reads.reads);
        }
        if fresh {
            self.copying = outer;
        }
        self.attempt_only = attempt;
        self.unblocking = unblocking;
    }

    fn read_ready(&self, w: VertexId, label: Option<Label>) -> bool {
        let w = self.store.deref(w);
        let x = self.store.v(w);
        // Once expansion finishes, even an absent field has a definite answer.
        // A definite failure also resolves a pending operand read.
        if x.status >= Status::Expanded
            && x.err
                .as_ref()
                .is_none_or(|e| label.is_none() && !e.is_incomplete())
        {
            return true;
        }
        match label {
            Some(l) => self
                .store
                .arc(w, l)
                .is_some_and(|a| self.store.v(a).arc_type == crate::ir::ArcType::Member),
            None => {
                x.err.is_none() && (x.scalar.is_some() || self.fields_known_source(w).is_some())
            }
        }
    }

    /// Go's Vertex.Internal includes fields under a let declaration.
    /// The declaration itself can own tasks for those fields.
    fn internal_read(&self, v: VertexId) -> bool {
        if self.let_vertices.is_empty() {
            return self.store.v(v).in_temp;
        }
        let parent = |&w: &VertexId| self.store.v(w).parent;
        !self.let_vertices.contains(&v)
            && (self.store.v(v).in_temp
                || std::iter::successors(parent(&v), parent)
                    .any(|p| self.let_vertices.contains(&p)))
    }

    /// Go's rootedTaskNode. Internal fields have no independent finalizer.
    /// Keep their remaining work on the field so all readers see its result.
    fn defer_internal_read(&mut self, ctx: NodeCtx) {
        let v = ctx.v;
        let owner = self
            .running_comp
            .map(|(w, ..)| w)
            .into_iter()
            .chain(self.parked.iter().rev().map(|c| c.v))
            .find(|&w| !self.internal_read(w))
            .or_else(|| self.parked.last().map(|c| c.v));
        if let Some(reader) = owner {
            self.store.vm(reader).extra().deferred_reads.push(v);
        }
        self.store.vm(v).extra().deferred_tasks = Some(Box::new(ctx));
    }

    /// ForClause.yield and initArcs both need the initial state of an arc.
    /// Keep the queue for the first reader that actually needs its value.
    pub(super) fn schedule_arc(&mut self, a: VertexId) {
        let x = self.store.v(a);
        if x.status == Status::Unprocessed
            && x.forward.is_none()
            && x.extra
                .as_ref()
                .and_then(|e| e.scheduled.as_ref())
                .is_none_or(|(n, _)| *n != x.conjuncts.len())
        {
            self.expand_to(a, Some(ReadMode::ArcType));
        }
    }

    fn schedule_conjuncts(&mut self, v: VertexId) -> NodeCtx {
        let saved = self
            .store
            .vm(v)
            .extra
            .as_mut()
            .and_then(|e| e.scheduled.take());
        let (start, mut ctx) = match saved {
            Some((n, ctx)) => (n, *ctx),
            None => {
                self.stat_unify(v);
                let mut ctx = NodeCtx::new(v);
                self.sync_lookups(&mut ctx);
                ctx.depth = self.depth(v);
                ctx.stat = crate::engine::stats::NodeStats::new(self.stat_counting(v));
                (0, ctx)
            }
        };
        let inherited = self.stat_inherited(v);
        let counting = ctx.stat.counting;
        // Snapshot the pending conjuncts before scheduling can add more.
        // A single declaration fits on the stack.
        let Some((first, rest)) = self.store.v(v).conjuncts[start..].split_first() else {
            return ctx;
        };
        let conjuncts = std::iter::once(first.clone()).chain(rest.to_vec());
        for (i, mut c) in conjuncts.enumerate() {
            ctx.stat.counting = counting && start + i >= inherited;
            // Go's combineCycleInfo applies the reader's cycle to the
            // initial conjuncts only, before they schedule their own tasks.
            if let Some(refs) = self.cycle_refs {
                c.close.cycle = CycleType::Cyclic;
                c.close.refs = refs;
            }
            self.add_conjunct(&mut ctx, c);
        }
        ctx.stat.counting = counting;
        ctx
    }

    fn expand_inner(&mut self, v: VertexId, mode: Option<ReadMode>) {
        // A loop binding can reach an arc directly, without looking up its
        // parent. Run any newly scheduled producers before reading the arc.
        if mode != Some(ReadMode::ArcType)
            && let Some(parent) = self.store.v(self.store.deref(v)).parent
            && self.store.v(parent).status == Status::Unprocessed
            && self
                .store
                .v(parent)
                .extra
                .as_ref()
                .and_then(|e| e.scheduled.as_ref())
                .is_some_and(|(_, ctx)| {
                    ctx.comps
                        .iter()
                        .any(|(_, output)| output.reserved || output.field_conjuncts)
                })
        {
            self.expand(parent);
        }
        let v = self.store.deref(v);
        let x = self.store.v(v);
        // A late value wakes just the tasks that were blocked. Keep all
        // earlier declarations and field identities on the original node.
        if x.status == Status::Expanded
            && self.cycle_waits.get(&v).is_some_and(|wait| {
                wait.reads
                    .iter()
                    .any(|&(w, label)| self.read_ready(w, label))
                    // OpContext.validate also waits on valueKnown. Once a
                    // resolver finishes without a value the guard can test
                    // the missing field, even when no member was inserted.
                    || wait.ctx.pending.iter().any(|(task, b, _)| {
                        matches!(task, Pending::Comp { .. })
                            && b.deferred.as_ref()
                                .and_then(|d| d.lookup_node)
                                .and_then(|n| self.store.v(n).err.as_ref())
                                .is_some_and(|e| self.resolver_finished(e))
                    })
            })
        {
            self.resume_cycle(v);
        }
        let x = self.store.v(v);
        let resume = x
            .extra
            .as_ref()
            .and_then(|e| e.deferred_tasks.as_ref())
            .is_some_and(|ctx| {
                if mode == Some(ReadMode::ForSource) {
                    !ctx.base_known && !ctx.comps.is_empty() && !self.field_set_known(ctx)
                } else {
                    !ctx.can_defer_comps(mode)
                }
            })
            && !(matches!(mode, Some(ReadMode::Scalar | ReadMode::Concrete))
                && x.scalar.is_some()
                && x.err.is_none());
        if !resume && x.status != Status::Unprocessed {
            return;
        }
        self.with_reader(v, |s| s.expand_ready(v, mode, resume));
    }

    pub(super) fn resume_cycle(&mut self, v: VertexId) {
        if self
            .store
            .v(v)
            .err
            .as_ref()
            .is_some_and(|b| b.code == ErrCode::Cycle)
            && let Some(wait) = self.cycle_waits.remove(&v)
        {
            let x = self.store.vm(v);
            x.err = None;
            x.status = Status::Unprocessed;
            x.extra().blocked_err = None;
            x.extra().scheduled = Some((x.conjuncts.len(), wait.ctx));
        }
    }

    /// A loop needs the membership of each reserved arc, but can read
    /// its value after the field set is fixed.
    fn field_set_known(&self, ctx: &NodeCtx) -> bool {
        ctx.pending.is_empty()
            && ctx.can_defer_comps(Some(ReadMode::Selector))
            && (!ctx.comps.iter().any(|(_, output)| output.reserved)
                || self
                    .store
                    .v(ctx.v)
                    .arcs
                    .iter()
                    .all(|&a| self.store.v(a).arc_type != crate::ir::ArcType::NotPresent))
    }

    fn can_suspend(&self, ctx: &NodeCtx, mode: Option<ReadMode>) -> bool {
        ctx.can_defer_comps(mode)
            && ctx.disjunctions.is_empty()
            && self.store.v(ctx.v).err.is_none()
            && self.store.v(ctx.v).scalar.is_none()
    }

    fn expand_ready(&mut self, v: VertexId, mode: Option<ReadMode>, resume: bool) {
        if let Err(b) = self.enter() {
            let vx = self.store.vm(v);
            vx.err = Some(b);
            vx.status = Status::Final;
            return;
        }
        let first_read = self.blocked_reads.len();
        if resume && let Some(mut ctx) = self.store.vm(v).extra().deferred_tasks.take() {
            let suspend = if let Some(ReadMode::Lookup(label)) = mode {
                self.run_lookup_producers(&mut ctx, Some(label));
                self.can_suspend(&ctx, Some(ReadMode::Selector))
            } else {
                false
            };
            if suspend {
                self.store.vm(v).extra().deferred_tasks = Some(ctx);
            } else {
                self.finish_expansion(*ctx, mode, first_read);
            }
            self.leave();
            return;
        }
        self.store.vm(v).status = Status::Expanding;
        let mut ctx = self.schedule_conjuncts(v);
        if mode == Some(ReadMode::ArcType) {
            let x = self.store.vm(v);
            x.status = Status::Unprocessed;
            x.extra().scheduled = Some((x.conjuncts.len(), Box::new(ctx)));
            self.leave();
            return;
        }
        // Go's updateScalar can satisfy scalarKnown before the scheduler
        // runs constraints. Those tasks still need the reader's final result.
        let x = self.store.v(v);
        if matches!(mode, Some(ReadMode::Scalar | ReadMode::Concrete))
            && !ctx.queue.is_empty()
            && x.scalar.as_ref().is_some_and(Value::is_concrete_scalar)
            && x.err.is_none()
            && (!self.parked.is_empty() || self.running_comp.is_some())
        {
            // A speculative branch may read a rooted scalar. It cannot
            // finish that scalar's constraints on behalf of the other branches.
            if self.internal_read(v) {
                self.defer_internal_read(ctx);
            } else if self.running_comp.is_some()
                || self
                    .disjunct_of
                    .values()
                    .any(|ds| ds.last().is_some_and(|&(d, _)| !self.is_ancestor(d, v)))
            {
                self.store.vm(v).extra().deferred_tasks = Some(Box::new(ctx));
            } else if let Some(reader) = self.parked.last_mut() {
                reader.waiting_scalars.push(ctx);
            }
            self.leave();
            return;
        }
        self.drain(&mut ctx);
        if let Some(readers) = self.scalar_readers.remove(&v) {
            for waiting in readers {
                crate::engine::grow_stack(|| self.complete_tasks(waiting));
            }
        }
        // processRef requests fieldConjunctsKnown before Vertex.lookup
        // selects an arc. Run only the producers of unreserved labels.
        if mode == Some(ReadMode::Selector)
            && ctx.comps.iter().any(|(_, output)| !output.field_conjuncts)
        {
            self.run_lookup_producers(&mut ctx, None);
        }
        // A selector only needs the declarations for its requested arc.
        // A scalar or diagnostic can leave all field producers pending.
        if self.can_suspend(&ctx, mode) {
            self.store.vm(v).extra().deferred_tasks = Some(Box::new(ctx));
            self.leave();
            return;
        }
        if mode == Some(ReadMode::ForSource)
            && ctx.pending.is_empty()
            && ctx.disjunctions.is_empty()
            // Go checks structural cycles when processing subfields.
            // A loop only needs the fields that were declared so far.
            && (ctx.only_cyclic() || self.field_set_known(&ctx))
        {
            if !ctx.only_cyclic() {
                self.mark_embedding_struct(&ctx);
            }
            ctx.base_known = true;
            self.store.vm(v).extra().deferred_tasks = Some(Box::new(ctx));
            self.leave();
            return;
        }
        // The reader can still use the frozen constraints before pending
        // errors are committed when the node finishes.
        let x = self.store.v(v);
        if x.extra.as_ref().is_some_and(|e| e.scalar_frozen)
            && x.kind != Kind::TOP
            && mode.is_some()
            && let Some(reader) = self.parked.last_mut()
        {
            reader.waiting_scalars.push(ctx);
            self.leave();
            return;
        }
        // Return a known scalar to the requesting expression before forcing
        // a constraint that needs its result. Resume it on the blocked field.
        if mode.is_some()
            && x.scalar.as_ref().is_some_and(Value::is_concrete_scalar)
            && x.err.is_none()
            && ctx
                .pending
                .iter()
                .any(|(_, b, failed)| !failed && b.code == ErrCode::Cycle)
            && let Some(reader) = self
                .parked
                .iter_mut()
                .rev()
                .find(|c| self.blocked_reads[first_read..].contains(&(c.v, None)))
        {
            reader.waiting_scalars.push(ctx);
        } else {
            self.finish_expansion(ctx, mode, first_read);
        }
        self.leave();
    }

    fn finish_expansion(&mut self, mut ctx: NodeCtx, mode: Option<ReadMode>, first_read: usize) {
        let v = ctx.v;
        // Go's evalArcTypes unifies pending arcs to arcTypeKnown. A parent
        // comprehension may declare the arc during this step, before its
        // own resolver tasks start. Already declared fields are unaffected.
        let pending: Vec<_> = if mode == Some(ReadMode::ForSource) && !ctx.comps.is_empty() {
            self.store
                .v(v)
                .arcs
                .iter()
                .copied()
                .filter(|&a| self.store.v(a).arc_type == crate::ir::ArcType::NotPresent)
                .collect()
        } else {
            Vec::new()
        };
        self.run_tasks(&mut ctx);
        for a in pending {
            if self.store.v(a).arc_type != crate::ir::ArcType::Member {
                continue;
            }
            self.schedule_arc(a);
            let x = self.store.vm(a);
            if !x.is_struct && !x.is_list && x.scalar.is_none() {
                let kind = x.kind;
                let extra = x.extra();
                if let Some((_, scheduled)) = &mut extra.scheduled
                    && !scheduled.queue.is_empty()
                    && scheduled.disjunctions.is_empty()
                {
                    scheduled.base_known = true;
                    extra.arc_base = Some(kind);
                }
            }
        }
        while self.reembed(&mut ctx) {
            self.run_tasks(&mut ctx);
        }
        let x = self.store.v(v);
        let reads = &self.blocked_reads[first_read..];
        if !reads.is_empty()
            && !ctx.pending.is_empty()
            && !x.is_disjunct
            && x.err.is_none()
            && !x.scalar.as_ref().is_some_and(Value::is_concrete_scalar)
            && ctx.disjunctions.is_empty()
            && x.extra.as_ref().is_none_or(|e| e.default_attempt.is_none())
            && ctx
                .pending
                .iter()
                .all(|(_, b, failed)| !failed && b.code == ErrCode::Cycle)
        {
            let reads = reads.to_vec();
            for (_, b, _) in &ctx.pending {
                self.add_err(v, b.clone());
            }
            let x = self.store.vm(v);
            x.status = Status::Expanded;
            if ctx
                .pending
                .iter()
                .all(|(p, ..)| matches!(p, Pending::Comp { .. }))
            {
                let err = x.err.clone();
                x.extra().blocked_err = err;
            }
            self.cycle_waits.insert(
                v,
                CycleWait {
                    reads,
                    ctx: Box::new(ctx),
                },
            );
            return;
        }
        if x.extra.as_ref().is_some_and(|x| x.temp_of.is_some()) && self.trials.is_empty() {
            self.unblock_inline_reads();
        }
        self.finish_pending(&mut ctx);
        // Go clones resolved references into each alternative. Replay
        // must retain their original target if finalization forwarded it.
        if !ctx.disjunctions.is_empty() {
            for (w, c, copied) in ctx
                .seen
                .iter()
                .map(|&(w, c)| (w, c, true))
                .chain(ctx.shared.iter().map(|s| (s.0, s.1, false)))
            {
                if c.refs.0 != 0 && self.store.v(w).shared && self.refs[c.refs.0 as usize].arc == w
                {
                    self.store
                        .vm(v)
                        .extra()
                        .shared_refs
                        .push(crate::store::ResolvedRef {
                            id: c.refs,
                            open: c.open,
                            copied,
                        });
                }
            }
        }
        if self.finish_sharing(&mut ctx, mode) {
            self.complete_tasks(ctx);
            return;
        }
        self.mark_embedding_struct(&ctx);
        // Go's `assertStructuralCycle` / `hasOnlyCyclicConjuncts`.
        ctx.cyclic_conjuncts.clear();
        self.sync_lookups(&mut ctx);
        if ctx.only_cyclic() {
            let node = self.store.v(v);
            // Go asserts structural cycles when processing subfields.
            // A selector only needs the field set of its operand.
            if matches!(
                mode,
                Some(ReadMode::Selector | ReadMode::Scalar | ReadMode::Concrete)
            ) || (node.extra.as_ref().is_some_and(|x| x.temp_of.is_some())
                && node.conjuncts.iter().all(|c| c.close.is_cyclic()))
            {
                self.store.vm(v).extra().pending_structural_cycle = true;
            } else {
                // reportCycleError uses the source of the active evaluation.
                // A builtin can be completing a field of an inline argument.
                let source = if !self.sharing_source.is_none() {
                    self.sharing_source
                } else if !self.builtin_source.is_none() {
                    self.builtin_source
                } else {
                    self.validator_src
                };
                let b = Bottom::new(ErrCode::StructuralCycle, "structural cycle")
                    .at(source)
                    .primary_if_placed();
                self.add_err(v, b.arc());
            }
        }
        // Resolve references before sibling embeddings add their own evidence.
        self.resolve_aliases(v, std::mem::take(&mut ctx.aliases));
        for scope in ctx.legacy.values() {
            self.allow_own_fields(v, scope);
        }
        if ctx.disjunctions.is_empty() && ctx.pending.is_empty() {
            self.store.vm(v).fields_known = true;
        }
        self.apply_patterns(v, &mut ctx.applied_patterns);
        // Recover the declarations merged by the previous step. Even in a
        // disjunct, checkTypos follows completeAllArcs because a field that
        // is later rejected can still cause reads of its siblings.
        if let Some(previous) = self.store.v(v).extra.as_ref().and_then(|e| e.previous) {
            self.merge_close_info(v, previous);
        }
        // A nested disjunction blocked on the reader cannot select a default
        // ahead of that reader. Resume it with the outer disjunct active.
        let x = self.store.v(v);
        if mode.is_some()
            && x.scalar.is_none()
            && x.err.is_none()
            && !ctx.disjunctions.is_empty()
            && let Some((reader, pos, read_mode)) =
                ctx.operand_waits
                    .iter()
                    .find_map(|&(target, pos, read_mode)| {
                        self.parked
                            .iter()
                            .rposition(|c| {
                                target == c.v
                                    && !c.disjunctions.is_empty()
                                    && self.store.v(c.v).scalar.is_none()
                            })
                            .map(|i| (i, pos, read_mode))
                    })
        {
            self.parked[reader]
                .waiting_disjunctions
                .push((ctx, pos, read_mode));
            return;
        }
        self.complete_tasks(ctx);
    }

    pub(super) fn run_active_disjunction(&mut self, owner: VertexId) {
        if self.store.v(owner).status == Status::Expanding
            && let Some(i) = self.parked.iter().rposition(|c| c.v == owner)
            && !self.parked[i].disjunctions.is_empty()
            && !self.parked[i].ancestor_cycle
            && self.init_arcs(owner)
        {
            let mut ctx = std::mem::replace(&mut self.parked[i], NodeCtx::new(owner));
            // The overlay restarts a resolver that was running when
            // the disjunction took over (Go's cloneScheduler).
            self.parked[i].resolver = ctx.resolver;
            self.process_active_disjunctions(&mut ctx);
            ctx.alternatives_evaluated = true;
            self.parked[i] = ctx;
        }
    }

    /// Once the field starts finalization, its cycle error is permanent.
    /// Release pending producers and finish any readers it still owns.
    pub(super) fn finish_cycle(&mut self, v: VertexId) {
        if let Some(wait) = self.cycle_waits.remove(&v) {
            // A lookup can yield before its source has determined its
            // scalar. Preserve a concrete error that arrived after the
            // pending arc was frozen, just as a later lookup would.
            for (w, label) in wait.reads {
                if label.is_some()
                    && let Some(b) = self.store.v(w).err.clone()
                    && b.deferred.as_ref().is_some_and(|d| d.concrete_cycle)
                {
                    self.add_err(v, b);
                }
            }
            self.complete_tasks(*wait.ctx);
        }
    }

    pub(super) fn complete_tasks(&mut self, mut ctx: NodeCtx) {
        let v = ctx.v;
        if !ctx.disjunctions.is_empty() {
            if ctx.ancestor_cycle {
                self.apply_disjunction_kinds(&ctx);
            } else if self.init_arcs(v) {
                self.process_disjunctions(&mut ctx);
            }
        }
        if let Some(ex) = &mut self.store.vm(v).extra {
            ex.completed = Vec::new();
        }
        for (waiting, ..) in std::mem::take(&mut ctx.waiting_disjunctions) {
            crate::engine::grow_stack(|| self.complete_tasks(waiting));
        }
        for waiting in std::mem::take(&mut ctx.waiting_scalars) {
            if let Err(err) = self.enter() {
                self.add_err(waiting.v, err);
                self.store.vm(waiting.v).status = Status::Final;
                continue;
            }
            let start = self.blocked_reads.len();
            crate::engine::grow_stack(|| self.finish_expansion(waiting, None, start));
            self.blocked_reads.truncate(start);
            self.leave();
        }
        // Go processDeferred takes over a failed read only when the reader
        // has no error of its own.
        let reads = self
            .store
            .vm(v)
            .extra
            .as_mut()
            .map_or_default(|e| std::mem::take(&mut e.deferred_reads));
        for w in reads {
            if self.fault(v).is_some() {
                break;
            }
            self.expand(w);
            if let Some((_, b)) = self.fault(w) {
                self.add_err(v, b);
            }
        }
        self.drop_comps(&mut ctx);
        // Go's evalArcTypes also schedules fields reserved by a
        // comprehension that produced no values.
        for i in 0..self.store.v(v).arcs.len() {
            let a = self.store.v(v).arcs[i];
            if self.store.v(a).arc_type == crate::ir::ArcType::NotPresent
                && !self
                    .store
                    .v(v)
                    .parent
                    .is_some_and(|p| self.pending_producer(p, v, self.store.v(a).label, None))
            {
                self.schedule_arc(a);
            }
        }
        self.stat_keep_infos(&mut ctx);
        let vx = self.store.vm(v);
        if vx.status == Status::Expanding {
            vx.status = Status::Expanded;
            // Go's validateScalar runs the collected checks once all tasks finish.
            if vx.scalar.is_some()
                && !vx.dynamic_binding
                && !vx.is_list
                && !vx.is_struct
                && !vx.is_disjunction
                && vx.forward.is_none()
            {
                self.run_checks(v);
            }
        }
        // A parent that is still processing declarations can refine a field
        // after a selector or for clause has already read it. Keep the queue
        // and resolver identities until that parent finishes.
        let x = self.store.v(v);
        if x.status != Status::Expanded {
            return;
        }
        let n = x.conjuncts.len();
        // A final alternative has a parent for its path, but it is not
        // a field of that parent. New declarations go to the original
        // vertex, never to the alternative being finalized.
        let final_alternative =
            x.has_choices() && !x.extra.as_ref().is_some_and(|e| e.attempt_only);
        let mut retain = !final_alternative
            && x.parent.is_some_and(|p| {
                let parent = self.store.v(p);
                parent.status <= Status::Expanding
                    || parent.extra.as_ref().is_some_and(|e| e.scheduled.is_some())
            });
        // A selector can finish reading a sibling before the sibling's
        // source has all its conjuncts (Go's addNotify2). Keep that reader
        // available even if its own parent has already finished.
        for &(source, ..) in &ctx.embeds {
            if self.store.v(source).status != Status::Final
                && self.embedding_parents(v, source).is_some()
            {
                let receivers = &mut self.store.vm(source).extra().receivers;
                if !receivers.contains(&v) {
                    receivers.push(v);
                }
                retain = true;
            }
        }
        if retain {
            self.store.vm(v).extra().scheduled = Some((n, Box::new(ctx)));
        }
    }

    /// Go's cloneScheduler transfers ready and waiting tasks to the
    /// alternatives. Keep the initialized fields, but do not run the same
    /// tasks again on the original arc if every alternative fails.
    pub(super) fn retire_arc_tasks(&mut self, a: VertexId) {
        let Some((n, mut ctx)) = self.store.vm(a).extra().scheduled.take() else {
            return;
        };
        ctx.queue.clear();
        ctx.disjunctions.clear();
        self.drop_comps(&mut ctx);
        self.store.vm(a).extra().scheduled = Some((n, ctx));
    }

    /// The comprehension tasks of `ctx` that never ran, dropped with it.
    fn drop_comps(&mut self, ctx: &mut NodeCtx) {
        let comps = std::mem::take(&mut ctx.comps).into_iter().map(|(p, _)| p);
        let pending = std::mem::take(&mut ctx.pending)
            .into_iter()
            .map(|(p, ..)| p);
        for p in comps.chain(pending) {
            if let Pending::Comp { comp, .. } = &p {
                self.comp_done(ctx.v, comp.body);
            }
        }
    }

    /// Runs the scheduled tasks, then the chosen disjunct terms, first come first served.
    pub(crate) fn drain(&mut self, ctx: &mut NodeCtx) {
        loop {
            // A suspended resolver has not yet contributed fields. Go
            // inserts the chosen term before restarting that task.
            let restart = !ctx.terms.is_empty()
                && ctx.queue.front().is_some_and(|t| match t {
                    Task::Expr { e, .. } => self.store.v(ctx.v).parent.is_some_and(|p| {
                        self.parked
                            .iter()
                            .rev()
                            .any(|c| c.v == p && c.resolver.is_some_and(|(r, _)| r == *e))
                    }),
                    _ => false,
                });
            if !restart && self.run_task(ctx, Pos::NONE) {
                continue;
            }
            // Finish propagating embedded fields before starting an alternative.
            // New fields in the overlay cannot feed back into the reference
            // that scheduled the disjunction.
            if !ctx.terms.is_empty() && !ctx.embeds.is_empty() {
                if self.reembed(ctx) {
                    continue;
                }
                if !ctx.comps.is_empty() {
                    return;
                }
                ctx.embeds.clear();
            }
            let Some((x, env, close, d, age)) = ctx.terms.pop_front() else {
                return;
            };
            // The overlay inherits fields created by tasks before the
            // disjunction starts, including computed labels.
            if let Some(parent) = self.store.v(ctx.v).parent {
                let mut pending = vec![(parent, ctx.v)];
                while let Some((from, to)) = pending.pop() {
                    for a in self.store.v(from).arcs.clone() {
                        let child = self.field_arc(to, self.store.v(a).label);
                        // initArcs initialized these fields before cloning
                        // the overlay, including pre-existing optional fields.
                        if self
                            .store
                            .v(a)
                            .extra
                            .as_ref()
                            .is_some_and(|e| e.scheduled.is_some())
                        {
                            self.schedule_arc(child);
                        }
                        if !self.store.v(a).arcs.is_empty() {
                            pending.push((a, child));
                        }
                    }
                }
            }
            ctx.inherited_waits = ctx.operand_waits.len();
            ctx.stat.counting = age == 0;
            // Go's disjunct starts from the state where the disjunction was met, once the
            // references before it were in: it keeps sharing as there (below).
            if !self.keep_disjunct_share(ctx, d, close) {
                self.unshare_ctx(ctx);
            }
            let mut close = close;
            close.set_optional();
            self.add_expr(ctx, x, env, close);
        }
    }

    /// Go's `validateValue`: a struct literal whose embeddings and comprehensions yielded no
    /// value (`{if false {1}}`) makes the vertex a struct, unless something top-like was
    /// unified in or the vertex is still waiting on work.
    fn mark_embedding_struct(&mut self, ctx: &NodeCtx) {
        let x = self.store.v(ctx.v);
        let structs = x.extra.as_ref().is_some_and(|e| !e.structs.is_empty());
        if structs
            && !ctx.base_known
            // Go's validateValue recognizes a struct before all embeddings
            // finish if a regular, non-optional field establishes its kind.
            && ((!ctx.has_top && ctx.comps.is_empty())
                || x.arcs.iter().any(|&a| {
                    let field = self.store.v(a);
                    field.label.is_regular() && field.arc_type <= crate::ir::ArcType::Required
                }))
            && ctx.pending.is_empty()
            && ctx.disjunctions.is_empty()
            && x.err.is_none()
            && x.scalar.is_none()
            && !(x.is_struct || x.is_list || x.is_disjunction)
            && x.kind.overlaps(Kind::STRUCT)
        {
            self.mark_struct(ctx.v, Pos::NONE, None, 0);
        }
    }

    /// Go's unblockTasks freezes the blocked condition before retrying
    /// the task. An unfinished product can still gain another constraint.
    fn freeze_operands(&mut self, ctx: &NodeCtx) -> bool {
        let v = self.store.v(ctx.v);
        if !v.has_choices() || v.extra.as_ref().is_some_and(|x| x.attempt_only) {
            return false;
        }
        let mut changed = false;
        let (outer, local) = ctx.operand_waits.split_at(ctx.inherited_waits);
        for &(w, pos, mode) in local {
            if mode != ReadMode::Concrete
                || outer.contains(&(w, pos, mode))
                || !self.task_running(w)
            {
                continue;
            }
            let target = self.store.vm(w);
            if target.status == Status::Expanding && target.scalar.is_none() {
                changed |= !std::mem::replace(&mut target.extra().scalar_frozen, true);
            }
        }
        changed
    }

    /// Finalizing an inline expression also unblocks tasks in the caller.
    /// Freeze the condition before retrying a task whose operand is still running.
    fn unblock_inline_reads(&mut self) {
        // Go freezes the entire batch before signaling the first task.
        // Reads registered during a retry belong to the next batch.
        let mut ready = Vec::new();
        for i in 0..self.parked.len() {
            if self.parked[i].pending.is_empty() {
                continue;
            }
            for (p, b, failed) in std::mem::take(&mut self.parked[i].pending) {
                if !failed
                    && let Pending::Operand {
                        target,
                        e,
                        env,
                        close,
                    } = p
                    && self.task_running(target)
                    && self.store.v(target).scalar.is_none()
                {
                    self.store.vm(target).extra().scalar_frozen = true;
                    ready.push((i, e, env, close));
                } else {
                    self.parked[i].pending.push((p, b, failed));
                }
            }
        }
        for (i, e, env, close) in ready {
            let v = self.parked[i].v;
            let mut ctx = std::mem::replace(&mut self.parked[i], NodeCtx::new(v));
            self.eval_task(&mut ctx, e, env, close);
            self.parked[i] = ctx;
        }
    }

    /// Retries pending work and runs comprehensions until nothing changes.
    pub(super) fn run_tasks(&mut self, ctx: &mut NodeCtx) {
        // A fixpoint: each round either makes progress or ends the loop.
        loop {
            let before = ctx.progress;
            // The retry records the reads that are still blocked. Keep
            // the outer waits so a copied task cannot freeze its caller.
            if self.store.v(ctx.v).has_choices() {
                ctx.operand_waits.truncate(ctx.inherited_waits);
            }
            let pending = std::mem::take(&mut ctx.pending);
            for (p, err, failed) in pending {
                if failed {
                    ctx.pending.push((p, err, failed));
                } else {
                    self.run_pending(ctx, p);
                }
            }
            self.drain(ctx);
            while let Some((task, _)) = ctx.comps.pop_front() {
                self.run_pending(ctx, task);
            }
            self.drain(ctx);
            if ctx.pending.is_empty() && ctx.comps.is_empty() {
                self.check_bounds(ctx.v);
                return;
            }
            if ctx.progress == before && !self.unblock(ctx) {
                if self.freeze_operands(ctx) {
                    continue;
                }
                break;
            }
        }
        self.check_bounds(ctx.v);
    }

    pub(super) fn finish_pending(&mut self, ctx: &mut NodeCtx) {
        // Every disjunct evaluates the conjuncts again, with its term: work that is incomplete
        // here may complete there (`if type == "bar"` beside `{type: "foo"} | {type: "bar"}`),
        // or the disjunct fails first (Go copies the blocked tasks into each disjunct).
        // A task that failed for good fails the node itself, before its disjunctions, which
        // inherit the error (Go's `runTask` adds it to the node).
        if !ctx.disjunctions.is_empty() {
            let (keep, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut ctx.pending)
                .into_iter()
                .partition(|(.., failed)| *failed);
            ctx.pending = keep;
            for (p, ..) in dropped {
                if let Pending::Comp { comp, .. } = &p {
                    self.comp_done(ctx.v, comp.body);
                }
            }
        }
        for (p, b, failed) in std::mem::take(&mut ctx.pending) {
            if let Pending::Comp { comp, .. } = &p {
                self.comp_done(ctx.v, comp.body);
            }
            // A reference cycle through a vertex that has a concrete value from another
            // conjunct is resolved by that value (`z3: z1 - 3, z3: 8`).
            let x = self.store.v(ctx.v);
            if b.code == ErrCode::Cycle
                && !failed
                && x.err.is_none()
                && x.scalar.as_ref().is_some_and(Value::is_concrete_scalar)
            {
                continue;
            }
            // The unplaced cycle sentinel is a pending value in a
            // disjunction. Only a failed dependency eliminates the branch.
            if failed && b.code == ErrCode::Cycle && !b.is_unplaced_cycle() {
                self.store.vm(ctx.v).extra().failed_cycle = true;
            }
            // processListLit and struct comprehensions both leave their
            // error on the task until finalization. A lookup can still
            // read the elements inserted before the blocked clause.
            let comp =
                matches!(p, Pending::Comp { .. } | Pending::List { .. }) && b.is_incomplete();
            if let Pending::List { literal, prefix } = p {
                let ConjExpr::Expr(e) = literal.expr else {
                    unreachable!("list literal")
                };
                self.insert_list_items(ctx.v, prefix, literal.close, self.prog.pos(e));
            }
            let first = self.store.v(ctx.v).err.is_none()
                || self.store.v(ctx.v).extra.as_ref().is_some_and(|e| {
                    e.blocked_err.is_some()
                        && e.blocked_err.as_ref().map(Arc::as_ptr)
                            == self.store.v(ctx.v).err.as_ref().map(Arc::as_ptr)
                });
            self.add_err(ctx.v, b);
            let err = self.store.v(ctx.v).err.clone();
            self.store.vm(ctx.v).extra().blocked_err = if comp && first { err } else { None };
        }
    }

    pub(crate) fn run_pending(&mut self, ctx: &mut NodeCtx, p: Pending) {
        match p {
            Pending::Operand { e, env, close, .. } => self.schedule_expr(ctx, e, env, close),
            Pending::Conj(c) | Pending::List { literal: c, .. } => {
                ctx.stat.retry = true;
                self.add_conjunct(ctx, c);
                ctx.stat.retry = false;
            }
            Pending::Dynamic {
                sid,
                idx,
                env,
                close,
            } => {
                let outer = std::mem::replace(&mut self.cycle_refs, close.cycle_refs());
                self.add_dynamic(ctx, sid, idx, env, close);
                self.cycle_refs = outer;
            }
            Pending::Comp { comp, env, close } => {
                let outer = std::mem::replace(&mut self.cycle_refs, close.cycle_refs());
                self.run_comprehension(ctx, &comp, env, close);
                self.cycle_refs = outer;
            }
        }
    }

    pub(crate) fn defer(&mut self, ctx: &mut NodeCtx, p: Pending, b: Arc<Bottom>) {
        self.defer_failed(ctx, p, b, false);
    }

    /// [`Engine::defer`], with whether the work failed for good.
    pub(super) fn defer_failed(
        &mut self,
        ctx: &mut NodeCtx,
        p: Pending,
        b: Arc<Bottom>,
        failed: bool,
    ) {
        if b.is_incomplete() {
            ctx.pending.push((p, b, failed));
        } else {
            if let Pending::Comp { comp, .. } = &p {
                self.comp_done(ctx.v, comp.body);
            }
            self.add_err(ctx.v, b);
        }
    }

    pub(crate) fn add_err(&mut self, v: VertexId, b: Arc<Bottom>) {
        self.unshare(v);
        let source = self
            .notifying
            .filter(|&(dst, _)| dst == v)
            .map_or(v, |(_, src)| src);
        let b = self.at_node(source, b);
        let vx = self.store.vm(v);
        vx.err = Some(match vx.err.take() {
            Some(e) => combine(e, b),
            None => b,
        });
    }

    /// `b` as an error of `v`: it keeps the path of the vertex it arose in (Go's `errNode`),
    /// also where a reference carries it to another field.
    pub(crate) fn at_node(&mut self, v: VertexId, b: Arc<Bottom>) -> Arc<Bottom> {
        // An unresolved reference can still take its reader's path. A
        // failed cycle is final and keeps the path where it occurred.
        if b.path.is_none() && (b.code != ErrCode::Cycle || self.store.v(v).failed_cycle()) {
            let mut e = (*b).clone();
            match self.call_rel_path(v) {
                Some(mut rel) => {
                    // A nested call already supplied the path below its site.
                    rel.extend(e.take_relative().unwrap_or_default());
                    e.deferred().relative = Some(rel);
                }
                None => {
                    let base = self.err_path(v);
                    let mut p = base.clone();
                    p.extend(e.take_relative().unwrap_or_default());
                    e.path = Some(p);
                    // Errors a validator listed on their own (matchN's failed schemas) are
                    // at their paths within the value it checked.
                    e.resolve_child_paths(&base);
                }
            }
            e.arc()
        } else {
            b
        }
    }

    pub(crate) fn add_conjunct(&mut self, ctx: &mut NodeCtx, c: Conjunct) {
        if c.close.from_def {
            self.store.vm(ctx.v).closed_recursive = true;
        }
        if let Err(b) = self.step() {
            self.add_err(ctx.v, b);
            return;
        }
        match c.expr {
            ConjExpr::Value(val, pos) => {
                ctx.mark_non_cyclic(c.close);
                self.count_conjunct(ctx, None);
                let mut close = c.close;
                // A vertex in a generated literal can cross a definition
                // boundary just like a field reference in source.
                if let Value::Vertex(w) = val
                    && close.scope == RefScope::Local
                    && self.scope_from_env(Some(c.env), w) == RefScope::External
                {
                    close.scope = RefScope::External;
                }
                self.add_value(ctx, val, close, pos);
            }
            ConjExpr::Expr(e) => self.add_expr(ctx, e, c.env, c.close),
        }
    }

    pub(crate) fn add_expr(&mut self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        let outer = std::mem::replace(&mut self.cycle_refs, close.cycle_refs());
        self.add_expr_inner(ctx, e, env, close);
        self.cycle_refs = outer;
    }

    fn schedule_expr(&self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        let task = Task::Expr {
            e,
            env,
            close,
            chain: self.copying.clone(),
        };
        // Go's scheduleConjunct postpones cyclic calls with references.
        if close.is_cyclic()
            && !ctx.noncyclic
            && !ctx.has_non_cycle
            && let Ir::Call { args, .. } = self.prog.ir(e)
            && args.iter().any(|&a| self.expr_has_resolver(a))
        {
            ctx.ancestor_cycle = true;
            ctx.cyclic_calls.push(task);
        } else {
            ctx.queue_task(task);
        }
    }

    fn expr_has_resolver(&self, e: ExprId) -> bool {
        crate::engine::grow_stack(|| match self.prog.ir(e) {
            Ir::Top
            | Ir::Bottom(_)
            | Ir::NoShare
            | Ir::Basic(_)
            | Ir::Bool(_)
            | Ir::Null
            | Ir::Num(_)
            | Ir::Str(_)
            | Ir::Bytes(_)
            | Ir::Builtin(_) => false,
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) => {
                self.expr_has_resolver(*x) || self.expr_has_resolver(*y)
            }
            Ir::Unary { x, .. } => self.expr_has_resolver(*x),
            Ir::Call { args, .. } => args.iter().any(|&x| self.expr_has_resolver(x)),
            Ir::List { elems, .. } => elems.iter().any(
                |item| matches!(item, crate::ir::ListElem::Expr(x) if self.expr_has_resolver(*x)),
            ),
            _ => true,
        })
    }

    fn add_expr_inner(&mut self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        self.count_conjunct(ctx, Some(e));
        // A closing call and its struct literal form one conjunct.
        let (e, close) = if matches!(self.prog.ir(e), Ir::Call { .. })
            && let Some((lit, closing, reclose)) = self.closed_literal(e)
        {
            let mut scope = close;
            if close.open {
                self.record_spread(ctx.v, close.group, closing);
            } else {
                scope.group = self.groups.scope(close.group, closing, reclose);
            }
            scope.def = self.new_def(close.def, self.prog.pos(lit));
            scope.def.stat = self.stat_literal(ctx, close.def.stat);
            (lit, scope)
        } else {
            (e, close)
        };
        let pos = self.prog.pos(e);
        ctx.mark_non_cyclic(close);
        match self.prog.ir(e) {
            Ir::NoShare => self.unshare_ctx(ctx),
            Ir::Top => {
                self.stat_scope_value(ctx.v, close.def.stat, false);
                ctx.progress += 1;
                ctx.has_top = true;
                ctx.update_cyclic_status(self, close);
                self.stat_info(ctx, close);
            }
            Ir::Struct(sid) => {
                let sid = *sid;
                self.unshare_ctx(ctx);
                ctx.update_cyclic_status(self, close);
                self.stat_info(ctx, close);
                self.stat_scope_value(ctx.v, close.def.stat, true);
                self.add_struct(ctx, sid, e, env, close, pos);
            }
            Ir::List { .. } => {
                self.unshare_ctx(ctx);
                ctx.update_cyclic_status(self, close);
                self.stat_info(ctx, close);
                // Go updates the kind when scheduling the literal. Its
                // elements can depend on tasks scheduled after it.
                self.meet_kind_only(ctx.v, Kind::LIST, Some(e), pos, close.def.id);
                self.schedule_expr(ctx, e, env, close);
            }
            Ir::Unify(x, y) => {
                let (x, y) = (*x, *y);
                let mut close = close;
                if close.open {
                    close.group = self.groups.spread(close.group);
                    close.open = false;
                }
                // A predeclared range is one value (Go's `Conjunction`): it sets the kind as such.
                let outer = self.cur_range;
                if self.prog.ranges.contains_key(&e) {
                    self.cur_range = Some(e);
                }
                self.add_expr(ctx, x, env, close);
                self.add_expr(ctx, y, env, close);
                self.cur_range = outer;
            }
            Ir::Disjunction { .. } => {
                self.stat_info(ctx, close);
                // A settled, single shared value stays shared when a term refers to a vertex
                // (Go: the disjuncts keep or end it on their own). Decided as Go's original
                // node scheduled the disjunction, which its disjuncts are cloned from: so also
                // where this disjunct has the term chosen or leaves it to a later step.
                if !self.keep_disjunct_share(ctx, e, close) {
                    self.unshare_ctx(ctx);
                }
                // Borrow the terms after updating the node. Each overlay
                // needs just its selected expression.
                let Ir::Disjunction {
                    elems,
                    has_defaults,
                } = self.prog.ir(e)
                else {
                    unreachable!()
                };
                let key = Self::disj_key(ctx, e);
                if let Some((i, age)) = self.choice(ctx.v, key) {
                    if let Some(&(x, _)) = elems.get(i) {
                        ctx.progress += 1;
                        if ctx.terms.is_empty() {
                            ctx.terms.reserve_exact(1);
                        }
                        // Nested choices replay in the order the overlays
                        // selected them, even if a later term is queued first.
                        let at = ctx.terms.partition_point(|t| t.4 >= age);
                        ctx.terms.insert(at, (x, env, close, e, age));
                    }
                    return;
                }
                if self.deferred(ctx.v, key) {
                    return;
                }
                let terms = elems
                    .iter()
                    .map(|&(x, m)| {
                        (
                            Conjunct {
                                expr: ConjExpr::Expr(x),
                                env,
                                close,
                            },
                            m,
                        )
                    })
                    .collect();
                ctx.schedule_disjunction(Disj {
                    key,
                    terms,
                    has_defaults: *has_defaults,
                });
            }
            Ir::Open(x) => {
                let x = *x;
                let close = CloseCtx {
                    open: true,
                    ..close
                };
                self.add_expr(ctx, x, env, close);
            }
            Ir::FieldRef { .. }
            | Ir::Selector { .. }
            | Ir::Index { .. }
            | Ir::LetRef { .. }
            | Ir::ValueRef { .. }
            | Ir::SelfRef
            | Ir::Import(_) => self.schedule_expr(ctx, e, env, close),
            _ if self.is_task(e) => {
                self.unshare_ctx(ctx);
                self.schedule_expr(ctx, e, env, close);
            }
            _ => {
                // A constant is Go's `Value`, inserted as is: `insertValueConjunct` unshares
                // once its kind is met (`add_value`). Other expressions are evaluated first.
                if !matches!(
                    self.prog.ir(e),
                    Ir::Basic(_)
                        | Ir::Null
                        | Ir::Bool(_)
                        | Ir::Num(_)
                        | Ir::Str(_)
                        | Ir::Bytes(_)
                        | Ir::Bottom(_)
                ) {
                    self.unshare_ctx(ctx);
                }
                self.eval_task(ctx, e, env, close);
            }
        }
    }

    pub(super) fn resolve_task(
        &mut self,
        ctx: &mut NodeCtx,
        e: ExprId,
        env: EnvId,
        close: CloseCtx,
    ) {
        // A nested resolver has its own OpContext error frame. Restore
        // the caller's frame even when an overlay takes over this task.
        let saved = self.resolver_error.take();
        self.resolve_task_inner(ctx, e, env, close);
        if let Some((v, err)) = std::mem::replace(&mut self.resolver_error, saved)
            && !ctx.alternatives_evaluated
        {
            self.add_err(v, err);
        }
    }

    fn resolve_task_inner(&mut self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        let target = ctx.v;
        let pos = self.prog.pos(e);
        let prior = ctx.resolver.replace((e, close.refs));
        let outer = std::mem::replace(&mut self.cycle_refs, close.cycle_refs());
        // An inline selection only processes the copied resolver as far
        // as the operand needs it (Go's attemptOnly lookup).
        let outer_attempt = self.attempt_only;
        self.attempt_only |= self
            .copying
            .last()
            .is_some_and(|&a| self.store.v(a).in_temp);
        let waits = self.waits;
        let resolved = self.parked(ctx, |s| {
            let result = s.resolve_ref(e, env, Some(ReadMode::Resolver(target)));
            // Bare value aliases and self references have no label lookup.
            if let Ok(Some(w)) = &result {
                s.record_read(*w, None);
            }
            result
        });
        self.attempt_only = outer_attempt;
        self.cycle_refs = outer;
        ctx.resolver = prior;
        if ctx.alternatives_evaluated {
            // The alternatives ran this resolver on their own overlays.
            return;
        }
        match resolved {
            Ok(Some(w)) => {
                // Go's processResolver checks the field before dereferencing
                // it. A regular field can open a definition it shares, but a
                // reference naming or crossing a definition closes it again.
                let open = close.open
                    || (self.shares_opened(w)
                        && !self.store.v(w).label.is_def()
                        && !self.names_definition(e)
                        && self.reference_scope(e, env, w) != RefScope::External);
                let w = self.store.deref_non_disjunct(w);
                // Go's `addResolver`: the reference is where what it brings in came from.
                let close = CloseCtx {
                    open,
                    scope: self.reference_scope(e, env, w),
                    via: close.via.or(Some(e)),
                    def: self.new_def(close.def, pos),
                    ..close
                };
                ctx.progress += 1;
                let sharing = ctx.share.is_some();
                self.add_resolved(ctx, w, e, env, close);
                // Go's scheduleVertexConjuncts initializes a new shared
                // target under the resolver's original cycle. Waiting for
                // finalizeSharing loses that chain on the target's fields.
                if !sharing && ctx.share == Some(w) {
                    self.cycle_refs = close.cycle_refs();
                    self.schedule_arc(w);
                    self.cycle_refs = outer;
                }
            }
            Ok(None) => unreachable!("only references are scheduled for resolution"),
            // A nil resolver in attemptOnly supplies no conjunct. Keep
            // the task if a parent comprehension can still add the field.
            Err(b) if self.nil_lookup.as_ref().is_some_and(|n| Arc::ptr_eq(n, &b)) => {}
            Err(b) => {
                let p = Pending::Conj(Conjunct {
                    expr: ConjExpr::Expr(e),
                    env,
                    close,
                });
                // A queued sibling can still supply fields to the operand,
                // even if the lookup itself did not suspend (issue 2052).
                // A failed field lookup cannot be satisfied by an
                // independent scalar conjunct of the receiving vertex.
                let absent = b
                    .deferred
                    .as_ref()
                    .and_then(|d| d.lookup_node)
                    .is_some_and(|w| {
                        self.store.v(w).status >= Status::Expanded
                            && !self.cycle_waits.contains_key(&w)
                    });
                let failed = (b.code == ErrCode::Incomplete
                    || absent
                    || b.deferred.as_ref().is_some_and(|d| d.disjunction.is_some()))
                    && self.waits == waits
                    && ctx.queue.is_empty()
                    && ctx.comps.is_empty();
                self.defer_failed(ctx, p, b, failed);
            }
        }
    }

    /// Evaluates `e` and unifies the result in (Go's `handleExpr`).
    pub(crate) fn eval_task(&mut self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        let waits = self.waits;
        let outer = std::mem::replace(&mut self.cycle_refs, close.cycle_refs());
        let first_wait = ctx.operand_waits.len();
        let first_read = self.blocked_reads.len();
        let prior = std::mem::replace(&mut ctx.expr_refs, close.refs);
        let prior_cycle = std::mem::replace(&mut ctx.expr_cycle, close.cycle);
        // The overlay inherits finished tasks. Re-evaluating the expression
        // can create a second comprehension with different bindings.
        let node = self.store.v(ctx.v);
        let inherited = node
            .parent
            .filter(|_| node.has_choices())
            .and_then(|p| self.store.v(p).extra.as_ref())
            .and_then(|ex| {
                ex.completed
                    .iter()
                    .find(|&&(x, scope, ..)| x == e && scope == env)
            });
        let mut source = None;
        let mut called = None;
        let mut kind = Kind::TOP;
        let val = if let Some(&(_, _, w, previous)) = inherited {
            kind = previous;
            Value::Vertex(w)
        } else if let Some(value) = self.take_reused_task(ctx.v, e, env) {
            value
        } else {
            self.parked(ctx, |s| {
                s.eval_argument(e, env, ReadMode::Value, &mut called, &mut source)
            })
        };
        ctx.expr_refs = prior;
        ctx.expr_cycle = prior_cycle;
        self.cycle_refs = outer;
        if ctx.alternatives_evaluated && self.store.v(ctx.v).err.is_some() {
            return;
        }
        // A provisional cycle contributes no value when the node settles.
        // Its other conjuncts still determine the result and its kind.
        if matches!(&val, Value::Bottom(b) if b.is_placeholder()) {
            return;
        }
        if let Value::Bottom(b) = &val
            && b.is_incomplete()
        {
            let p = if b.code == ErrCode::Cycle
                && let Some(&(target, ..)) = ctx
                    .operand_waits
                    .iter()
                    .skip(first_wait)
                    .find(|(_, _, mode)| *mode == ReadMode::Concrete)
            {
                Pending::Operand {
                    target,
                    e,
                    env,
                    close,
                }
            } else {
                Pending::Conj(Conjunct {
                    expr: ConjExpr::Expr(e),
                    env,
                    close,
                })
            };
            // A cached dependency can still wake this task. A disjunction
            // can only inherit a wait registered on its own scheduler.
            let failed = self.waits == waits
                && (self.blocked_reads.len() == first_read
                    || self.store.v(ctx.v).is_disjunct
                    || !ctx.disjunctions.is_empty());
            self.defer_failed(ctx, p, b.clone(), failed);
            return;
        }
        // insertValueConjunct checks the aggregate kind before
        // scheduling any elements. A bottom kind contributes no terms. Pending
        // elements have top kind and must still run in the receiving scope.
        let form = self.argument_form(called, &val);
        if matches!(
            form,
            crate::builtin::ArgumentForm::Conjunction | crate::builtin::ArgumentForm::Disjunction
        ) {
            kind = self.argument_kind(&val, form);
        }
        if kind != Kind::TOP && !self.meet_kind(ctx.v, kind, &val, Pos::NONE, close.def.id) {
            return;
        }
        // A builtin has no source. Closing a scalar returns the argument
        // unchanged, including its source, even through nested calls.
        let pos = if matches!(self.prog.ir(e), Ir::Builtin(_)) {
            Pos::NONE
        } else {
            self.preserved_scalar_pos(e, &val, called, source)
                .unwrap_or_else(|| self.prog.pos(e))
        };
        if let Value::Vertex(w) = val {
            self.store
                .vm(ctx.v)
                .extra()
                .completed
                .push((e, env, w, kind));
        }
        // A stored unary plus must keep the literal of its operand after
        // the inline disjunction's temporary vertex leaves the expression.
        if let Some(v) = source
            && let Ir::Unary {
                op: crate::ir::UnOp::Pos,
                x,
            } = *self.prog.ir(e)
            && let Some(lit) = self.scalar_literal(x, env, Some(v), &val)
            && self.prog.lit_text(lit).is_some()
        {
            self.store.vm(ctx.v).extra().literal = Some(lit);
        }
        self.add_value_or_defer(ctx, val, e, env, close, pos);
    }

    fn add_value_or_defer(
        &mut self,
        ctx: &mut NodeCtx,
        val: Value,
        e: ExprId,
        env: EnvId,
        close: CloseCtx,
        pos: Pos,
    ) {
        if let Value::Bottom(b) = &val
            && b.is_incomplete()
        {
            let p = Pending::Conj(Conjunct {
                expr: ConjExpr::Expr(e),
                env,
                close,
            });
            let b = b.clone();
            self.defer(ctx, p, b);
            return;
        }
        ctx.origin = Some(e);
        self.add_value(ctx, val, close, pos);
        ctx.origin = None;
    }

    fn disj_key(ctx: &mut NodeCtx, e: ExprId) -> DisjKey {
        let n = if let Some(o) = ctx.occurrences.iter_mut().find(|(x, _)| *x == e) {
            o.1 += 1;
            o.1
        } else {
            ctx.occurrences.push((e, 0));
            0
        };
        DisjKey::Expr(e, n)
    }

    /// Whether the disjunction `key` is left to a later step of `v`'s cross product.
    fn deferred(&self, v: VertexId, key: DisjKey) -> bool {
        self.store
            .v(v)
            .extra
            .as_ref()
            .is_some_and(|e| e.deferred.contains(&key))
    }

    /// The term index and number of newer choices. The newest choice
    /// starts fresh work. Older choices replay the inherited state.
    pub(super) fn choice(&self, v: VertexId, key: DisjKey) -> Option<(usize, usize)> {
        self.store
            .v(v)
            .extra
            .as_ref()?
            .choices
            .iter()
            .rev()
            .enumerate()
            .find_map(|(age, &(k, i))| (k == key).then_some((i as usize, age)))
    }

    /// The number of ancestors of `v` (Go's `nodeContext.depth`).
    pub(crate) fn depth(&self, v: VertexId) -> u32 {
        let mut n = 0;
        let mut cur = self.store.v(v).parent;
        while let Some(c) = cur {
            n += 1;
            cur = self.store.v(c).parent;
        }
        n
    }

    fn inline_root(&self, mut v: VertexId) -> Option<VertexId> {
        while self.store.v(v).in_temp {
            let node = self.store.v(v);
            if node.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                return Some(v);
            }
            v = node.parent?;
        }
        None
    }

    /// Whether an inline value (`({_i: w, o: _i.app}).o`) lies between ancestor `a` and `v`:
    /// it is evaluated only as far as it is selected, so it does not repeat `a` structurally.
    pub(crate) fn inline_between(&self, a: VertexId, v: VertexId) -> bool {
        // Without a temporary at or above `v` there is none between; with one, the root (never
        // a temporary) bounds it.
        if !self.store.v(v).in_temp {
            return false;
        }
        if a == VertexId(0) {
            return true;
        }
        let mut cur = Some(v);
        while let Some(c) = cur
            && c != a
        {
            let x = self.store.v(c);
            if x.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                return true;
            }
            cur = x.parent;
        }
        false
    }

    /// Whether `a` is `v` or one of its ancestors.
    pub(crate) fn is_ancestor(&self, a: VertexId, v: VertexId) -> bool {
        let mut cur = Some(v);
        while let Some(c) = cur {
            if c == a {
                return true;
            }
            cur = self.store.v(c).parent;
        }
        false
    }

    /// Go's refScope and crossesDefinition. A selection made outside a
    /// definition keeps its requirements even when evaluated inside it.
    fn reference_scope(&self, mut e: ExprId, mut env: EnvId, w: VertexId) -> RefScope {
        let mut lets = Vec::new();
        let scope = loop {
            match *self.prog.ir(e) {
                Ir::Selector { x, .. } | Ir::Index { x, .. } => e = x,
                Ir::Open(_) => return RefScope::Detached,
                Ir::LetRef { up, id } => {
                    if lets.contains(&id) {
                        return RefScope::Local;
                    }
                    lets.push(id);
                    env = self.env_up(env, up);
                    e = self.prog.let_expr(id);
                }
                Ir::FieldRef { up, .. } | Ir::ValueRef { up, .. } => {
                    break Some(self.env_up(env, up));
                }
                Ir::Import(_) => break None,
                _ => break Some(env),
            }
        };
        self.scope_from_env(scope, w)
    }

    fn scope_from_env(&self, scope: Option<EnvId>, w: VertexId) -> RefScope {
        let mut def = self.store.v(w).parent;
        while let Some(d) = def
            && !self.store.v(d).label.is_def()
        {
            def = self.store.v(d).parent;
        }
        let Some(def) = def else {
            return RefScope::Local;
        };
        let Some(env) = scope else {
            return RefScope::External;
        };
        let v = self.store.deref(self.store.env(env).vertex);
        if self.is_ancestor(def, v) {
            RefScope::Internal
        } else if self.store.v(v).in_temp {
            RefScope::Detached
        } else {
            RefScope::External
        }
    }

    /// Whether a reference to `w` carries the closedness `w` inherited from an enclosing
    /// definition. Go keeps it only where `w` is part of a definition, directly or through
    /// structure sharing (`a: #A` makes `a.b` the definition's `b`); selecting into a value
    /// that only unifies a definition with more (`p: #P, p: {...}`) gives an open value.
    pub(crate) fn keeps_closedness(&self, w: VertexId, scope: RefScope) -> bool {
        if scope == RefScope::Detached
            || (scope == RefScope::Internal && !self.store.v(w).label.is_def())
        {
            return false;
        }
        let mut cur = Some(w);
        while let Some(u) = cur {
            let x = self.store.v(u);
            // The parent of an inline value records its evaluation scope,
            // not a definition that closes the selected fields.
            if x.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                return false;
            }
            if x.label.is_def() {
                return true;
            }
            if let [c] = x.conjuncts.as_slice()
                && let ConjExpr::Expr(e) = c.expr
                && matches!(
                    self.prog.ir(e),
                    Ir::FieldRef { .. }
                        | Ir::Selector { .. }
                        | Ir::Index { .. }
                        | Ir::ValueRef { .. }
                        | Ir::Import(_)
                )
            {
                return true;
            }
            cur = x.parent;
        }
        false
    }

    /// `c` without the group it inherited from an enclosing definition, unless `keep`.
    pub(crate) fn drop_inherited(&self, mut c: Conjunct, keep: bool) -> Conjunct {
        if !keep && self.groups.is_inherited(c.close.group) {
            c.close.group = GroupId::NONE;
        }
        c
    }

    /// Go's `processResolver`: `w`, which reference `x` resolved to, is unified in unless
    /// the reference is a cycle.
    fn add_resolved(
        &mut self,
        ctx: &mut NodeCtx,
        w: VertexId,
        x: ExprId,
        env: EnvId,
        close: CloseCtx,
    ) {
        let pos = self.prog.pos(x);
        let node = self.store.v(ctx.v);
        let mut w = w;
        let mut close = close;
        let mut copied = false;
        if node.is_disjunct
            && let Some(parent) = node.parent
            && let Some(ex) = &self.store.v(parent).extra
        {
            for prior in &ex.shared_refs {
                let r = self.refs[prior.id.0 as usize];
                if r.x == x && self.store.deref_non_disjunct(r.arc) == w {
                    w = r.arc;
                    close.open = prior.open;
                    close.scope = self.reference_scope(x, env, w);
                    copied = prior.copied;
                    break;
                }
            }
        }
        let Some(close) = self.detect_cycle(ctx, w, x, env, close, pos) else {
            // Go's linkCyclicResolver: a reference dropped as a cycle
            // still shares the declarations of the first resolver.
            if !close.open && !close.group.is_none() {
                self.unified_before(ctx, w, close);
            }
            // Either a cycle or unified with another conjunct: no longer sharing.
            self.unshare_ctx(ctx);
            ctx.progress += 1;
            return;
        };
        // Go's processResolver propagates a structural cycle already on the
        // resolved vertex, including one inherited from a finalized child.
        // Replaying the template here would create the same cycle again.
        if let Some((_, err)) = self.fault(w)
            && err.code == ErrCode::StructuralCycle
        {
            // processResolver leaves the error on its task. Other
            // resolvers can still share a target before getErr publishes
            // the failure, without replaying that target's disjunctions.
            let task = Pending::Conj(Conjunct {
                expr: ConjExpr::Expr(x),
                env,
                close,
            });
            ctx.pending.push((task, err, true));
            return;
        }
        // Go's addResolver reuses the first reference's ID. addReplacement
        // links it to an earlier enclosing declaration before arc deduplication.
        if let Some((_, first)) = ctx.seen.iter().find(|(arc, _)| *arc == w) {
            let parent = self.defs[close.def.id as usize].0;
            let id = first.def.id;
            if parent != 0 && parent < id && self.defs[id as usize].0 == 0 {
                self.defs[id as usize].0 = parent;
            }
        }
        self.add_vertex(ctx, w, close, pos, copied);
    }

    /// Go's `detectCycle`: the closedness context to unify `w` in with, or `None` to skip
    /// it, as a reference cycle or a structural cycle parked until the vertex has a value of
    /// its own (`markCyclic`).
    fn detect_cycle(
        &mut self,
        ctx: &mut NodeCtx,
        w: VertexId,
        x: ExprId,
        env: EnvId,
        mut close: CloseCtx,
        pos: Pos,
    ) -> Option<CloseCtx> {
        if self.underlying(w) == self.underlying(ctx.v) {
            return Some(close);
        }
        self.sync_lookups(ctx);
        // A reference to an ancestor, or to a vertex being evaluated, is a structural cycle.
        if self.has_ancestor(ctx.v, w) {
            if let Some(extra) = &mut self.store.vm(ctx.v).extra
                && extra.temp_of.is_some()
            {
                extra.inline_ancestor_cycle = true;
            }
            return ctx.mark_cyclic(w, close, pos, true);
        }
        // Optional conjuncts that went round a cycle once proceed unchecked while the vertex
        // has other evidence.
        if ctx.noncyclic && close.cycle == CycleType::Maybe {
            return Some(close);
        }
        // A pending share is already the node's BaseValue in Go. In
        // a & b, record b against a while the node still shares a, so
        // the same pair on a later pass is recognized as equality.
        let v = self.sharing_identity(ctx.share.unwrap_or(ctx.v));
        // A selected disjunct retains the original arc for replay.
        let identity = self.underlying(
            self.store
                .v(w)
                .forward
                .filter(|&f| self.store.v(f).selected_disjunct())
                .unwrap_or(w),
        );
        let mut chain_step = false;
        let mut r = close.refs;
        while r.0 != 0 {
            let n = self.refs[r.0 as usize];
            r = n.next;
            if n.x == x
                && let Some((a, b, expr)) = self.inline_roots(w, n.arc)
            {
                // A reference can select a fresh inline vertex on every turn.
                // Compare the arguments only when the earlier instantiation
                // encloses this one. Adjacent applications can return equal data.
                let envs = [a, b].map(|t| self.store.v(t).conjuncts[0].env);
                if !close.is_cyclic()
                    && self.instantiated_within(envs[0], b)
                    && self.same_inline_operands(a, b, expr, envs)
                {
                    let err = Bottom::new(ErrCode::StructuralCycle, "structural cycle")
                        .at(pos)
                        .primary_if_placed();
                    self.add_err(ctx.v, err.arc());
                    return None;
                }
                if self.sharing_identity(n.node) == v {
                    if chain_step {
                        continue;
                    }
                    // A chain of distinct bindings can re-enter one node
                    // in the scope of that node or the previous selection.
                    let scope = self.store.deref(self.store.env(env).vertex);
                    if scope == v
                        || self
                            .store
                            .v(n.arc)
                            .parent
                            .is_some_and(|p| self.store.deref(p) == scope)
                    {
                        chain_step = true;
                        continue;
                    }
                    return ctx.mark_cyclic(w, close, pos, false);
                }
                // An ancestor cycle survives even when the arguments differ
                // or an argument has no value that can be compared yet.
                if self.store.v(w).parent == Some(a)
                    && self
                        .store
                        .v(a)
                        .extra
                        .as_ref()
                        .is_some_and(|e| e.inline_ancestor_cycle)
                {
                    return ctx.mark_cyclic(w, close, pos, true);
                }
            }
            if n.arc != identity {
                continue;
            }
            // The same reference on the same node is equality (`x: x`).
            if self.sharing_identity(n.node) == v {
                return None;
            }
            // An optional conjunct may go round once more while the vertex has other
            // conjuncts, forgetting the references that led to it.
            if close.cycle == CycleType::Optional && ctx.noncyclic {
                close.cycle = CycleType::Maybe;
                // A pattern unifying with itself is a reference cycle.
                if n.depth == ctx.depth {
                    return None;
                }
                close.refs = crate::store::RefId(0);
                close.via = None;
                return Some(close);
            }
            // A different reference reaching a vertex with conjuncts of its own is the
            // structure shared again, not a cycle; unless it re-enters a disjunction from an
            // inline value.
            // An alternative replays its inline parent's conjuncts.
            let node = self.store.v(ctx.v);
            let inline = |v| {
                self.store
                    .v(v)
                    .extra
                    .as_ref()
                    .is_some_and(|e| e.temp_of.is_some())
            };
            let dynamic = node.is_disjunct && (inline(ctx.v) || node.parent.is_some_and(inline));
            if n.x != x
                && ctx.has_non_cycle
                && ctx.noncyclic
                && !(dynamic && self.has_disjunct_conjunct(w))
            {
                continue;
            }
            return ctx.mark_cyclic(w, close, pos, false);
        }
        self.refs.push(crate::store::RefNode {
            x,
            arc: identity,
            node: v,
            next: close.refs,
            depth: ctx.depth,
        });
        close.refs = crate::store::RefId(u32::try_from(self.refs.len() - 1).unwrap_or(0));
        Some(close)
    }

    /// Go's `hasAncestor`: `w` is `v` or an ancestor of it, or its fields are being evaluated
    /// (`hasDepthCycle`: a lower evaluation depth).
    fn has_ancestor(&self, v: VertexId, w: VertexId) -> bool {
        self.choice_depth_cycle(w)
            || self.active_field_ancestor(w)
            || (self.is_ancestor(w, v) && !self.inline_between(w, v))
            || (w != v && self.store.v(self.store.deref(w)).status == Status::Finalizing)
    }

    /// Go's `processRef` sets `hasNonCycle` on the node read: picks up such lookups.
    fn sync_lookups(&self, ctx: &mut NodeCtx) {
        let x = self.store.v(ctx.v);
        if x.extra.as_ref().is_some_and(|e| e.looked_up) {
            ctx.has_non_cycle = true;
        }
    }

    /// Go's `hasDisjunctConjunct`.
    pub(super) fn has_disjunct_conjunct(&self, w: VertexId) -> bool {
        self.store.v(w).conjuncts.iter().any(|c| match c.expr {
            ConjExpr::Expr(e) => self.expr_has_disjunct(e),
            ConjExpr::Value(Value::Vertex(v), _) => self.store.v(v).is_disjunction,
            ConjExpr::Value(..) => false,
        })
    }

    /// Follow only the expressions that scheduling flattens into the same node.
    /// A disjunction in a field belongs to that field's own evaluation.
    fn expr_has_disjunct(&self, e: ExprId) -> bool {
        crate::engine::grow_stack(|| match self.prog.ir(e) {
            Ir::Disjunction { .. } => true,
            Ir::Unify(x, y) => self.expr_has_disjunct(*x) || self.expr_has_disjunct(*y),
            Ir::Struct(id) => self
                .prog
                .strukt(*id)
                .decls
                .iter()
                .any(|d| matches!(d, crate::ir::Decl::Embed(x) if self.expr_has_disjunct(*x))),
            _ => false,
        })
    }

    /// Unifies the conjuncts of `w` into the vertex being expanded.
    fn add_vertex(
        &mut self,
        ctx: &mut NodeCtx,
        w: VertexId,
        close: CloseCtx,
        pos: Pos,
        copied: bool,
    ) {
        if close.open || self.groups.is_spread(close.group) {
            self.embed_closed(ctx.v, w, close.group);
        }
        let same = self.underlying(w) == self.underlying(ctx.v);
        if same && !close.open && !close.group.is_none() {
            for c in &self.store.v(w).conjuncts {
                let root = c.close.group;
                if !root.is_none() && root != close.group {
                    ctx.aliases.push((close.group, root));
                }
            }
        }
        if same || ctx.seen.contains(&(w, close)) {
            ctx.progress += 1;
            return;
        }
        // Held, not unified in: a reference met later still unifies it in (Go's `addShared`
        // leaves `arcMap` alone).
        // A resolver copied before an alternative started already queued
        // its conjuncts, even if its target now shares the held reference.
        if !copied && self.keeps_sharing(ctx, w, close) {
            ctx.progress += 1;
            ctx.shared.push((w, close, pos, self.copying.clone()));
            return;
        }
        if self.unified_before(ctx, w, close) {
            return;
        }
        ctx.progress += 1;
        if !copied && self.can_share(ctx, w, close) {
            ctx.share = Some(w);
            ctx.shared.push((w, close, pos, self.copying.clone()));
            return;
        }
        self.copy_vertex(ctx, w, close, pos);
    }

    /// Whether `w` was unified in before, so that only its closedness applies now.
    pub(crate) fn unified_before(
        &mut self,
        ctx: &mut NodeCtx,
        w: VertexId,
        close: CloseCtx,
    ) -> bool {
        self.stat_replacement(ctx, w, close.def.stat);
        if ctx.seen.contains(&(w, close)) {
            ctx.progress += 1;
            return true;
        }
        // Each vertex is unified in once (Go's `arcMap`): unification is idempotent, so its
        // declarations only need to be allowed by the new groups too. That takes an earlier
        // context that put them in groups: under a spread at the top (`#Base...`) they landed in
        // none, so the vertex is unified in again for a closed context (`#Project`).
        let olds: Vec<CloseCtx> = (ctx.seen.iter())
            .filter(|(x, _)| *x == w)
            .map(|&(_, c)| c)
            .collect();
        if !olds.is_empty() {
            let keep = self.keeps_closedness(w, close.scope);
            let conjuncts = self.store.v(w).conjuncts.clone();
            for old in olds {
                let mut pairs = Vec::new();
                let mut usable = true;
                for c in &conjuncts {
                    let c = self.drop_inherited(c.clone(), keep);
                    let n = self.combine_ctx(c.close, close).group;
                    let o = self.combine_ctx(c.close, old).group;
                    if n != o && !n.is_none() {
                        // A spread added the enclosing group's fields. Its
                        // permissions carry over only if the definition itself
                        // accepts every field.
                        let reclose = old.open && !close.open && !c.close.group.is_none();
                        if o.is_none() || (reclose && !self.has_ellipsis(&c.expr)) {
                            usable = false;
                            break;
                        }
                        pairs.push((n, o));
                    }
                }
                if usable {
                    ctx.progress += 1;
                    for p in pairs {
                        ctx.note_embedding(
                            self,
                            CloseCtx {
                                group: p.0,
                                ..if close.def.embedding == 0 { old } else { close }
                            },
                        );
                        if !ctx.aliases.contains(&p) {
                            ctx.aliases.push(p);
                        }
                    }
                    return true;
                }
            }
        }
        false
    }

    /// Unifies the conjuncts of `w` into the vertex being expanded (see `add_vertex`).
    pub(crate) fn copy_vertex(
        &mut self,
        ctx: &mut NodeCtx,
        w: VertexId,
        close: CloseCtx,
        pos: Pos,
    ) {
        // Go's arcMap schedules an external vertex only once. A second
        // copy for closedness must keep its original position. A field
        // of the node being built can still acquire new conjuncts.
        let definition = self.store.v(w).label.is_def()
            || close.scope == RefScope::External
            || close.via.is_some_and(|e| self.names_definition(e));
        let mut close = close;
        close.def.stat = self.stat_resolver(ctx, w, close.def.stat, definition && !close.open);
        let mut placement = close;
        placement.from_def |= definition;
        if self.store.v(w).parent != Some(ctx.v)
            && let Some((_, first)) = ctx.seen.iter().find(|(arc, _)| *arc == w)
        {
            placement.via = first.via;
        }
        ctx.seen.push((w, close));
        if self.let_vertices.contains(&w)
            && self.store.v(self.store.deref(w)).status != Status::Final
        {
            self.stat_alloc(w);
        }
        if self.store.v(w).conjuncts.is_empty() || self.store.v(w).evaluated_data() {
            self.add_computed(ctx, w, close);
            return;
        }
        // Copies between fields of the same inline expression are checked
        // by detect_cycle and the destination's own arc map. A reference
        // marked cyclic can still contribute to a node with independent
        // constraints. The copied fields inherit the cycle.
        if self.copying.contains(&w)
            && !(close.is_cyclic() && ctx.noncyclic && ctx.has_non_cycle)
            && self
                .inline_root(w)
                .is_none_or(|root| self.inline_root(ctx.v) != Some(root))
        {
            // Inside an inline value (`total: list.Sum([for v in s {v}])` inside `s`) the
            // cycle only builds new copies: structural. Otherwise a reference cycle, which a
            // concrete conjunct may still resolve (`X: b1, X: 5.0`).
            let code = if self.inline_between(VertexId(0), ctx.v) {
                ErrCode::StructuralCycle
            } else {
                ErrCode::Cycle
            };
            let source = if code == ErrCode::StructuralCycle && !self.builtin_source.is_none() {
                self.builtin_source
            } else {
                pos
            };
            let b = Bottom::new(code, "structural cycle")
                .at(source)
                .primary_if_placed();
            self.add_err(ctx.v, b.arc());
            return;
        }
        // Go's splitPackage establishes one boundary for all files when
        // a package is referenced, unless an enclosing literal owns it.
        if placement.def.outer == 0
            && placement.def.embedding == 0
            && !placement.open
            && self.store.v(w).parent.is_none()
            && let Some(pkg) = self.pkgs.iter().find(|p| p.root == Some(w))
            && pkg.files.iter().any(|&e| {
                let Ir::Struct(s) = *self.prog.ir(e) else {
                    return false;
                };
                let lit = self.prog.strukt(s);
                lit.legacy_embed && lit.has_embed()
            })
        {
            placement.def.outer = placement.def.id;
        }
        self.copying.push(w);
        let keep = self.keeps_closedness(w, close.scope);
        // Go notifies the embedding synchronously when copying a conjunct
        // adds another one to the source. Process those before its siblings.
        let mut copied = self.store.v(w).conjuncts.len();
        let mut scheduled = std::collections::VecDeque::new();
        // scheduleVertexConjuncts follows the live length, including
        // declarations added through synchronous notifications.
        let mut index = 0;
        while let Some(c) = self.store.v(w).conjuncts.get(index).cloned() {
            index += 1;
            let c = self.drop_inherited(c, keep);
            let close = self.combine_ctx(c.close, placement);
            self.add_conjunct(ctx, Conjunct { close, ..c });
            if copied == self.store.v(w).conjuncts.len() {
                continue;
            }
            // Only immediate values propagate synchronously. Tasks from
            // the new conjuncts run after the original source's tasks.
            let outer = self.notifying.replace((ctx.v, w));
            std::mem::swap(&mut ctx.queue, &mut scheduled);
            while let Some(c) = self.store.v(w).conjuncts.get(copied).cloned() {
                copied += 1;
                let c = self.drop_inherited(c, keep);
                let close = self.combine_ctx(c.close, placement);
                self.add_conjunct(ctx, Conjunct { close, ..c });
            }
            std::mem::swap(&mut ctx.queue, &mut scheduled);
            self.notifying = outer;
        }
        ctx.queue.append(&mut scheduled);
        self.copying.pop();
        // A source can still receive declarations while this
        // receiver is running. Register it once (Go's addNotify2).
        let receiver = self.store.v(ctx.v);
        let dynamic = receiver.extra.as_ref().is_some_and(|x| x.temp_of.is_some());
        if (!receiver.in_temp || dynamic)
            && self.store.v(w).status != Status::Final
            && !ctx.embeds.iter().any(|(registered, ..)| *registered == w)
            && let Some(parents) = self.embedding_parents(ctx.v, w)
        {
            self.stats.counts.notifications += 1;
            ctx.embeds.push((w, copied, placement, parents));
        }
    }

    /// Unifies a value into the vertex being expanded.
    pub(crate) fn add_value(&mut self, ctx: &mut NodeCtx, val: Value, close: CloseCtx, pos: Pos) {
        ctx.progress += 1;
        let origin = ctx.origin.take();
        // Top keeps sharing; a vertex with conjuncts is a reference (`add_vertex`).
        let reference = match &val {
            Value::Top => true,
            Value::Vertex(w) => {
                // Structure sharing retains the reference conjunct, including
                // the definition it names. Only a selected disjunct replaces it.
                let node = self.store.v(*w);
                (node.selected_disjunct() || !node.conjuncts.is_empty())
                    && (node.forward.is_none() || node.shared)
            }
            _ => false,
        };
        // Go's `insertValueConjunct` unshares a vertex value at once, other values once their
        // kind is met (`meet_with`).
        if !reference && matches!(val, Value::Vertex(_) | Value::Func(..) | Value::Fn(_)) {
            self.unshare_ctx(ctx);
        }
        // Go inserts bottom before updateNodeType. It contributes no kind.
        if !matches!(val, Value::Bottom(_)) && (!matches!(val, Value::Vertex(_)) || !reference) {
            self.stat_info(ctx, close);
        }
        // Go's Builtin.BareValidator applies when inserting a conjunct.
        // A unary builtin returning bottom can validate a value even
        // though calling it with no arguments is an error.
        let val = match val {
            Value::Func(f, None)
                if self.registry.func(f).is_some_and(|fun| {
                    fun.params.len() == 1 && (fun.validator || fun.result == Kind::BOTTOM)
                }) =>
            {
                Value::Validator(Arc::new(Validator::bare(f, Vec::new())))
            }
            other => other,
        };
        match val {
            Value::Top => {
                self.stat_scope_value(ctx.v, close.def.stat, false);
                ctx.has_top = true;
                ctx.update_cyclic_status(self, close);
            }
            Value::Vertex(w) => {
                if reference {
                    // insertValueConjunct records a computed struct marker
                    // before scheduling the vertex's own conjuncts.
                    if origin.is_some() && self.store.v(w).is_struct {
                        self.stat_info(ctx, close);
                        self.mark_struct(ctx.v, pos, None, close.def.id);
                    }
                    // Go registers a closed vertex before deciding whether
                    // to share it. A disjunction delegates this to its terms.
                    let node = self.store.v(w);
                    let mut close = close;
                    if !node.is_disjunction
                        && ((origin.is_some() && node.closed_recursive)
                            || node.allowed().iter().any(|a| {
                                self.groups.closing(a.group)
                                    == crate::engine::closedness::Closing::Once
                            }))
                    {
                        close.def.stat = self.stat_resolver(ctx, w, close.def.stat, !close.open);
                    }
                    self.add_vertex(ctx, w, close, pos, false);
                    return;
                }
                self.expand(w);
                let w = self.store.deref(w);
                if self.store.v(w).is_disjunction {
                    ctx.update_cyclic_status(self, close);
                    // Go's insertValueConjunct marks computed alternatives
                    // optional, just as scheduleConjunct does for source.
                    let mut close = close;
                    close.set_optional();
                    let terms: Vec<(Conjunct, bool)> = self
                        .store
                        .v(w)
                        .disjunction_values()
                        .into_iter()
                        .map(|d| {
                            (
                                Conjunct {
                                    expr: ConjExpr::value(d.value),
                                    env: crate::store::EnvId(0),
                                    close,
                                },
                                d.mode == crate::kind::DefaultMode::Is,
                            )
                        })
                        .collect();
                    let has_defaults = terms.iter().any(|t| t.1);
                    let key = origin.map_or(DisjKey::Value(w), |e| Self::disj_key(ctx, e));
                    if let Some((i, age)) = self.choice(ctx.v, key) {
                        if let Some((c, _)) = terms.into_iter().nth(i) {
                            let counting = std::mem::replace(&mut ctx.stat.counting, age == 0);
                            self.add_conjunct(ctx, c);
                            ctx.stat.counting = counting;
                        }
                        return;
                    }
                    if self.deferred(ctx.v, key) {
                        return;
                    }
                    ctx.schedule_disjunction(Disj {
                        key,
                        terms,
                        has_defaults,
                    });
                    return;
                }
                if self.store.v(w).conjuncts.is_empty() || self.store.v(w).evaluated_data() {
                    // A data struct contributes only its fields (Go's insertValueConjunct).
                    if !self.store.v(w).is_struct {
                        ctx.update_cyclic_status(self, close);
                    }
                    if self.store.v(w).is_list {
                        ctx.queue_task(Task::ListVertex(w, close));
                    } else {
                        self.add_computed(ctx, w, close);
                    }
                } else {
                    self.add_vertex(ctx, w, close, pos, false);
                }
            }
            other => {
                // Go's `insertValueConjunct`: `!=null` and validators of any kind are
                // top-like, so an enclosing literal with embeddings is not made a struct.
                if match &other {
                    Value::Bound(BoundOp::Ne, x, ..) => matches!(**x, Value::Null),
                    // Go's `BuiltinValidator.Kind`: the kind of its first parameter.
                    Value::Validator(vd) => self
                        .registry
                        .func(vd.func)
                        .is_some_and(|f| f.params.first() == Some(&Kind::TOP)),
                    _ => false,
                } {
                    ctx.has_top = true;
                }
                // A validator taking schemas (`matchN`) leaves the fields to them: Go opens the
                // struct it is in.
                if let Value::Validator(vd) = &other
                    && !close.group.is_none()
                    && self.registry.func(vd.func).is_some_and(|f| f.raw)
                    && self
                        .constraint_kind(&other)
                        .overlaps(Kind::LIST | Kind::STRUCT)
                {
                    self.declare_open(ctx.v, close.group);
                }
                let mut other = other;
                if let Value::Validator(vd) = &mut other {
                    let info = &mut Arc::make_mut(vd).close;
                    info.refs = close.refs;
                    info.cycle = close.cycle;
                }
                let failed = matches!(other, Value::Bottom(_));
                self.meet_with(ctx.v, other, pos, close.def.id, &mut |e| {
                    e.unshare_ctx(ctx);
                    // Go narrows the kind before resuming cyclic references.
                    // A failed expression supplies no evidence to resume them.
                    if !failed {
                        ctx.update_cyclic_status(e, close);
                    }
                });
            }
        }
    }

    /// Unifies an already evaluated vertex without conjuncts (a builtin result).
    pub(super) fn add_computed(&mut self, ctx: &mut NodeCtx, w: VertexId, close: CloseCtx) {
        let v = ctx.v;
        let mut wx = self.store.v(w).clone();
        let data = wx.evaluated_data();
        if let Some(e) = wx.err {
            self.add_err(v, e);
        }
        if let Some(s) = wx.scalar {
            // Go's `insertValueConjunct` of the vertex's value: where that is written.
            let from = wx.extra.as_ref().map_or(0, |e| e.scalar_from as usize);
            let p = wx.pos.get(from).copied().unwrap_or(Pos::NONE);
            self.meet(v, s, p, close.def.id);
            // The supplying scalar can be a decoded document. Preserve
            // its literal after the call's evaluation tasks are released.
            if let Some(lit) = wx.extra.as_ref().and_then(|e| e.literal)
                && self.store.v(v).scalar_pos == self.prog.pos(lit)
            {
                self.store.vm(v).extra().literal = Some(lit);
            }
        } else if wx.kind != crate::kind::Kind::TOP && !wx.is_struct && !wx.is_list {
            self.meet(v, Value::Basic(wx.kind), wx.kind_pos, close.def.id);
        }
        if let Some(ex) = &wx.extra {
            if let Some(checks) = &ex.checks {
                for (c, p) in &checks.constraints {
                    self.meet(v, c.clone(), *p, close.def.id);
                }
            }
            for a in &ex.allowed {
                self.ensure_groups(v, a.group);
                for &l in &a.labels {
                    self.declare_label(v, a.group, l);
                }
                if a.open {
                    self.declare_open(v, a.group);
                }
            }
        }
        let lit = wx.extra.as_ref().and_then(|e| e.literal);
        if wx.is_struct {
            let fresh = self.store.v(v).kind_expr == crate::store::KindExpr::None;
            self.mark_struct(v, Pos::NONE, lit, close.def.id);
            // Go's `updateNodeType` with the vertex as the kind expression, at its position.
            if lit.is_none() && fresh && !self.kind_conflicted(v) {
                let vx = self.store.vm(v);
                vx.kind_expr = crate::store::KindExpr::Vertex(w);
                vx.kind_pos = wx.pos.first().copied().unwrap_or(Pos::NONE);
            }
            // Go appends the struct literals of the vertex (`n.node.Structs`).
            let structs = wx
                .extra
                .as_mut()
                .map_or_else(Vec::new, |e| std::mem::take(&mut e.structs));
            let ex = self.store.vm(v).extra();
            for s in structs {
                if !ex.structs.iter().any(|r| r.sid == s.sid) {
                    ex.structs.push(s);
                }
            }
        }
        if wx.is_list {
            self.mark_list(v, Pos::NONE, lit, close.def.id);
            if wx.list_open {
                self.store.vm(v).list_open = true;
            }
            let closed = wx.extra.as_ref().is_some_and(|e| e.list_len.is_some());
            let n = u32::try_from(wx.arcs.len()).unwrap_or(u32::MAX);
            let p = lit.map_or(Pos::NONE, |e| self.prog.pos(e));
            if !self.record_list_len(v, n, p, closed, true) {
                return;
            }
        }
        for a in wx.arcs {
            let ax = self.store.v(a);
            if data && ax.arc_type != crate::ir::ArcType::Member {
                continue;
            }
            let (label, at) = (ax.label, ax.arc_type);
            let cc = self.child_ctx(close, label, u32::MAX);
            self.insert_field(
                v,
                label,
                at,
                Conjunct {
                    expr: ConjExpr::value(Value::Vertex(a)),
                    env: crate::store::EnvId(0),
                    close: cc,
                },
                close.group,
                wx.pos.first().copied().unwrap_or(Pos::NONE),
            );
        }
    }
}
