//! Counting Go's evaluation statistics (`cue/stats.Counts`) on our vertex lifecycle.
//!
//! The counters do not steer evaluation. Each is counted where Go's evaluator counts it:
//!
//! - `Unifications`: Go's `scheduleConjuncts`, once per vertex that is evaluated, but not for
//!   a disjunct (Go clones the node with its conjuncts already scheduled).
//! - `Allocs`, `Reused`, `Freed`: Go's `nodeContext` free list (`newNodeContext`,
//!   `freeNodeContext`). A vertex gets a node context when it is inserted as an arc, first
//!   evaluated, or created as a disjunct; it gives it back when Go's `reclaimTempBuffers`
//!   (after a vertex is finalized) or `freeDisjunct` would. A fresh context starts with an
//!   empty free list ([`Engine::new_op_context`]).

use crate::engine::Engine;
use crate::engine::unify::NodeCtx;
use crate::ir::{ExprId, Ir};
use crate::stats::{EVAL_VERSION, Stats};
use crate::store::{CloseCtx, Status, VertexId};

/// The vertex has a node context (Go's `Vertex.state != nil`).
const STATE: u8 = 1;
/// The vertex had its conjuncts scheduled (Go's `nodeContext.isInitialized`).
const UNIFIED: u8 = 2;
/// The vertex is a disjunct (Go's cloned node, `nodeContext.isDisjunct`).
const DISJUNCT: u8 = 4;
/// The vertex is not counted: Go builds it finished, with no node context (a
/// comprehension's key binding), has no node for it at all (the frame of a literal in
/// `def` output), or evaluates it in an `OpContext` whose statistics it drops (a builtin
/// package). The arcs and disjuncts of such a vertex inherit this.
const DETACHED: u8 = 8;
/// [`IN_DISJUNCT`] is known for the vertex.
const KNOWN: u8 = 16;
/// The vertex is a disjunct or lies within one (Go's `nodeContext.isDisjunct`, a flag of
/// the node rather than a walk up its ancestors).
const IN_DISJUNCT: u8 = 32;
/// A comprehension binding can still read this inline value.
const ESCAPES: u8 = 64;
/// evalStateCI retained the owner while its concrete default completed.
const RETAINED: u8 = 128;

/// The statistics of an engine and the bookkeeping behind them.
#[derive(Debug, Clone)]
pub(crate) struct Counter {
    pub(crate) counts: Stats,
    /// Node contexts in Go's free list of the current `OpContext`.
    free: i64,
    /// Wrapper being completed by a different context in value.Make.
    foreign_wrapper: Option<VertexId>,
    /// Per vertex: [`STATE`], [`UNIFIED`], [`DISJUNCT`], [`DETACHED`], [`KNOWN`],
    /// [`IN_DISJUNCT`], [`ESCAPES`], [`RETAINED`].
    flags: Vec<u8>,
    /// Go's overlay copies reqDefIDs from the preceding cross product.
    resolvers: crate::hash::FxMap<VertexId, Vec<(VertexId, u32)>>,
    /// Original arcs whose already scheduled conjuncts are replayed in an overlay.
    inherited: crate::hash::FxMap<VertexId, VertexId>,
    /// Inline vertices created by the tasks of each node (Go's toFree).
    inline: crate::hash::FxMap<VertexId, Vec<VertexId>>,
    /// Shared references count only when finalized or unshared (decShared).
    shared: crate::hash::FxMap<VertexId, (usize, usize)>,
    /// Local requirement sets before inheritance in Go's getReqSets.
    requirements: crate::hash::FxMap<VertexId, Vec<Requirement>>,
    /// Parent of each typo-check `defID`. Zero denotes the root.
    pub(crate) def_parents: Vec<u32>,
    /// Entries in Go's replaceIDs that cannot use a direct parent link.
    redirects: crate::hash::FxMap<VertexId, i64>,
    /// The `conjunctInfo` of vertices within disjuncts, which Go merges when it drops a
    /// duplicate disjunct (`mergeCloseInfo`).
    infos: crate::hash::FxMap<VertexId, Vec<u32>>,
}

/// Go's filterTop keeps a scope containing both a struct and top.
#[derive(Clone, Debug)]
struct Requirement {
    id: u32,
    top: bool,
    structure: bool,
}

impl Requirement {
    fn new(id: u32) -> Self {
        Self {
            id,
            top: false,
            structure: false,
        }
    }
    fn active(&self) -> bool {
        !self.top || self.structure
    }
}

/// What a Go node context records that the statistics depend on.
#[derive(Clone, Debug)]
pub(crate) struct NodeStats {
    /// Conjuncts added count as scheduled ones. A disjunct adds the conjuncts of the vertex
    /// again before its term, which Go's clone had scheduled already: they do not count, but
    /// are recorded below as the clone's copies.
    pub(crate) counting: bool,
    /// The next conjunct is one scheduled before, retried: it does not count again.
    pub(crate) retry: bool,
    /// The vertices references brought in, with their `defID` (Go's `reqDefIDs`).
    reqs: Vec<Resolver>,
    /// The `defID`s of the conjuncts that gave a value (Go's `conjunctInfo`).
    infos: Vec<u32>,
    /// The references held while sharing were recorded (Go's `shareDecremented`).
    shared_done: bool,
}

#[derive(Clone, Debug)]
struct Resolver {
    target: VertexId,
    id: u32,
    // A replayed resolver inherits the ID, but must replay its first
    // parent assignment before repeated references count as redirects.
    has_parent: bool,
}

impl NodeStats {
    pub(super) fn remap(&mut self, transfer: &mut crate::runtime::transfer::Transfer<'_>) {
        for req in &mut self.reqs {
            req.target = transfer.vertex(req.target);
            req.id = transfer.stat_id(req.id);
        }
        for id in &mut self.infos {
            *id = transfer.stat_id(*id);
        }
    }

    pub(crate) fn new(counting: bool) -> NodeStats {
        NodeStats {
            counting,
            retry: false,
            reqs: Vec::new(),
            infos: Vec::new(),
            shared_done: false,
        }
    }
}

impl Default for Counter {
    fn default() -> Self {
        Counter {
            counts: Stats {
                eval_version: EVAL_VERSION,
                ..Stats::default()
            },
            free: 0,
            foreign_wrapper: None,
            flags: Vec::new(),
            inline: crate::hash::FxMap::default(),
            shared: crate::hash::FxMap::default(),
            resolvers: crate::hash::FxMap::default(),
            inherited: crate::hash::FxMap::default(),
            def_parents: vec![0],
            redirects: crate::hash::FxMap::default(),
            requirements: crate::hash::FxMap::default(),
            infos: crate::hash::FxMap::default(),
        }
    }
}

impl Counter {
    fn has(&self, v: VertexId, f: u8) -> bool {
        self.flags.get(v.0 as usize).is_some_and(|x| x & f != 0)
    }

    fn set(&mut self, v: VertexId, f: u8, on: bool) {
        let i = v.0 as usize;
        if self.flags.len() <= i {
            self.flags.resize(i + 1, 0);
        }
        if on {
            self.flags[i] |= f;
        } else {
            self.flags[i] &= !f;
        }
    }
}

impl Engine {
    /// The statistics counted so far.
    pub fn stats(&self) -> Stats {
        self.stats.counts
    }

    /// A reader in a fresh `OpContext` encounters a generation mismatch only
    /// if the original node still owns its state. This precedes the finality check.
    pub(crate) fn stat_foreign_read(&self, v: VertexId, reader: &mut Stats) {
        if self.stats.has(v, STATE) {
            reader.generation_mismatch += 1;
        }
    }

    /// Encode completes the shared source before the wrapper's own arcs.
    pub(crate) fn finalize_schema(&mut self, v: VertexId) {
        if let Some(source) = self.store.v(v).extra.as_ref().and_then(|x| x.wrapped) {
            self.finalize(source);
            let outer = self.stats.foreign_wrapper.replace(v);
            self.finalize(v);
            self.stats.foreign_wrapper = outer;
        } else {
            self.finalize(v);
        }
    }

    /// Context.BuildExpr resolves a decoded expression in its own context.
    /// Context.make reads that state from a fresh context. The original
    /// context owns the work and free list, independent of the validator.
    pub(crate) fn build_data_root(&mut self, v: VertexId) {
        let mut caller = std::mem::take(&mut self.stats.counts);
        let free = std::mem::take(&mut self.stats.free);
        self.expand(v);
        self.stat_foreign_read(v, &mut caller);
        self.finalize(v);
        self.stats.free = free;
        self.stats.counts = caller;
    }

    /// `CompileBytes` runs in a separate context with shared statistics.
    pub(crate) fn compile_data_root(&mut self, v: VertexId) {
        let free = std::mem::take(&mut self.stats.free);
        self.finalize(v);
        self.stats.free = free;
    }

    /// Starts counting for a new Go `OpContext`: its free list starts empty.
    pub(crate) fn new_op_context(&mut self) {
        self.stats.free = 0;
    }

    /// Whether what is added to `v` counts (see [`NodeStats::counting`]).
    pub(crate) fn stat_counting(&self, v: VertexId) -> bool {
        !self.stats.has(v, DISJUNCT | DETACHED)
    }

    /// Marks `v` as a disjunct being created (Go's `logDoDisjunct` and the clone's
    /// `newNodeContext`).
    pub(crate) fn stat_disjunct(&mut self, of: VertexId, v: VertexId) {
        if self.stats.has(of, DETACHED) {
            self.stats.set(v, DETACHED, true);
            return;
        }
        self.stats.counts.disjuncts += 1;
        self.stats.set(v, DISJUNCT, true);
        // The overlay inherits the outer scopes allocated before scheduling.
        if let Some(reqs) = self.stats.requirements.get(&of) {
            self.stats.requirements.insert(v, reqs.clone());
        }
        self.stat_alloc(v);
    }

    /// Marks `v` as a vertex Go builds finished (see [`DETACHED`]).
    pub(crate) fn stat_detached(&mut self, v: VertexId) {
        self.stats.set(v, DETACHED, true);
    }

    /// Go's `newNodeContext`, if `v` has no node context yet.
    pub(crate) fn stat_alloc(&mut self, v: VertexId) {
        if self.stats.has(v, STATE | DETACHED) {
            return;
        }
        if let Some(p) = self.store.v(v).parent
            && self.stats.has(p, DETACHED)
        {
            self.stats.set(v, DETACHED, true);
            return;
        }
        self.stats.set(v, STATE, true);
        if self.stats.free > 0 {
            self.stats.free -= 1;
            self.stats.counts.reused += 1;
        } else {
            self.stats.counts.allocs += 1;
        }
    }

    /// Go's `freeNodeContext`, if `v` has a node context.
    fn stat_free(&mut self, v: VertexId) {
        if !self.stats.has(v, STATE) {
            return;
        }
        self.stats.shared.remove(&v);
        self.stats.set(v, STATE, false);
        self.stats.free += 1;
        self.stats.counts.freed += 1;
    }

    pub(super) fn stat_inherited(&self, v: VertexId) -> usize {
        self.stats
            .inherited
            .get(&v)
            .map_or(0, |&origin| self.store.v(origin).conjuncts.len())
    }

    /// Go's `scheduleConjuncts`: `v` is evaluated for the first time.
    pub(crate) fn stat_unify(&mut self, v: VertexId) {
        self.stat_alloc(v);
        if self.stats.has(v, UNIFIED | DISJUNCT | DETACHED) {
            return;
        }
        self.stats.set(v, UNIFIED, true);
        if let Some(parent) = self.store.v(v).parent {
            let origin = if self.stats.has(parent, DISJUNCT) {
                self.store.v(parent).parent
            } else {
                self.stats.inherited.get(&parent).copied()
            };
            if let Some(w) = origin.and_then(|p| self.store.arc(p, self.store.v(v).label))
                && self.stats.has(w, UNIFIED)
            {
                self.stats.inherited.insert(v, w);
                return;
            }
        }
        self.stats.counts.unifications += 1;
    }

    /// Go's `Stats::conjuncts`, counted at the end of `scheduleConjunct`: every conjunct
    /// but a `&` (whose operands count) and a closed literal (`close({...})`).
    pub(crate) fn count_conjunct(&mut self, ctx: &mut NodeCtx, e: Option<ExprId>) {
        if std::mem::take(&mut ctx.stat.retry) || !ctx.stat.counting {
            return;
        }
        if let Some(e) = e {
            match self.prog.ir(e) {
                Ir::Unify(..) => return,
                Ir::Call { .. } if !self.is_task(e) => return,
                _ => {}
            }
        }
        self.stats.counts.conjuncts += 1;
    }

    /// Go's `getNextDefID`. Only counted for conjuncts that count.
    fn stat_next_def(&mut self, counting: bool, parent: u32) -> u32 {
        let id = u32::try_from(self.stats.def_parents.len()).unwrap_or(u32::MAX);
        self.stats.def_parents.push(parent);
        if counting {
            self.stats.counts.num_close_ids += 1;
        }
        id
    }

    /// Keep a literal scope even when it is open (Go's newReq).
    pub(super) fn stat_literal(&mut self, ctx: &NodeCtx, parent: u32) -> u32 {
        self.stat_scope(ctx.v, ctx.stat.counting, parent)
    }

    /// Go's addConjuncts requests the bare state before scheduling the inputs.
    pub(super) fn stat_split_scope(&mut self, v: VertexId, parent: u32) -> u32 {
        self.stat_alloc(v);
        self.stat_scope(v, self.stat_counting(v), parent)
    }

    fn stat_scope(&mut self, v: VertexId, counting: bool, parent: u32) -> u32 {
        let id = self.stat_next_def(counting, parent);
        self.stats
            .requirements
            .entry(v)
            .or_default()
            .push(Requirement::new(id));
        id
    }

    /// A disjunction started by another running task inherits only
    /// the constraint groups already inserted when it started.
    pub(super) fn process_active_disjunctions(&mut self, ctx: &mut NodeCtx) {
        self.stats.infos.insert(ctx.v, ctx.stat.infos.clone());
        self.process_disjunctions(ctx);
        self.stats.infos.remove(&ctx.v);
    }

    pub(super) fn stat_save_resolvers(&mut self, ctx: &NodeCtx) {
        if !ctx.stat.reqs.is_empty() {
            self.stats.resolvers.insert(
                ctx.v,
                ctx.stat.reqs.iter().map(|r| (r.target, r.id)).collect(),
            );
        }
    }

    /// Go's addReplacement runs even if arcMap already scheduled the target.
    pub(super) fn stat_replacement(&mut self, ctx: &mut NodeCtx, w: VertexId, from: u32) {
        if from == 0 {
            return;
        }
        let Some(r) = ctx.stat.reqs.iter_mut().find(|r| r.target == w) else {
            return;
        };
        let parent = &mut self.stats.def_parents[r.id as usize];
        if from < r.id && !r.has_parent && (*parent == 0 || *parent == from) {
            *parent = from;
            r.has_parent = true;
        } else if from != r.id {
            *self.stats.redirects.entry(ctx.v).or_default() += 1;
        }
    }

    /// Go's addResolver reuses a reference ID. A later closed reference
    /// can activate a requirement ignored for an earlier open reference.
    pub(super) fn stat_resolver(
        &mut self,
        ctx: &mut NodeCtx,
        w: VertexId,
        parent: u32,
        closed: bool,
    ) -> u32 {
        let id = if let Some(r) = ctx.stat.reqs.iter().find(|r| r.target == w) {
            r.id
        } else {
            let x = self.store.v(ctx.v);
            let origin = x.extra.as_ref().and_then(|e| e.previous).or(x.parent);
            let inherited = origin
                .filter(|_| self.stats.has(ctx.v, DISJUNCT))
                .and_then(|v| self.stats.resolvers.get(&v))
                .and_then(|ids| ids.iter().find(|(target, _)| *target == w))
                .map(|&(_, id)| id);
            let id = inherited.unwrap_or_else(|| self.stat_next_def(ctx.stat.counting, parent));
            ctx.stat.reqs.push(Resolver {
                target: w,
                id,
                has_parent: parent != 0,
            });
            id
        };
        if closed {
            let reqs = self.stats.requirements.entry(ctx.v).or_default();
            if !reqs.iter().any(|r| r.id == id) {
                reqs.push(Requirement::new(id));
            }
        }
        id
    }

    /// Record the declarations that contribute to each enclosing scope.
    pub(super) fn stat_scope_value(&mut self, v: VertexId, mut id: u32, structure: bool) {
        let Some(reqs) = self.stats.requirements.get_mut(&v) else {
            return;
        };
        while id != 0 {
            if let Some(req) = reqs.iter_mut().find(|r| r.id == id) {
                req.structure |= structure;
                req.top |= !structure;
            }
            id = self.stats.def_parents[id as usize];
        }
    }

    /// Go's getReqSets includes inherited sets even after a one-level
    /// closure expires. A hidden field inherits only the sets that
    /// contributed to one of its declarations.
    pub(super) fn stat_requirements(&mut self, mut v: VertexId) {
        let Some(local) = self.stats.requirements.get(&v) else {
            return;
        };
        if self.stats.has(v, DETACHED) {
            return;
        }
        let mut redirects = self.stats.redirects.get(&v).copied().unwrap_or_default();
        let mut count = local.iter().filter(|r| r.active()).count();
        let mut visible = None;
        while let Some(parent) = self.field_parent(v) {
            if !self.stats.has(parent, STATE) {
                break;
            }
            redirects += self
                .stats
                .redirects
                .get(&parent)
                .copied()
                .unwrap_or_default();
            if visible.is_none() && !self.store.v(v).label.is_data() {
                let mut ids = crate::hash::FxSet::default();
                for c in &self.store.v(v).conjuncts {
                    let mut id = c.close.def.stat;
                    while id != 0 && ids.insert(id) {
                        id = self.stats.def_parents[id as usize];
                    }
                }
                visible = Some(ids);
            }
            if let Some(reqs) = self.stats.requirements.get(&parent) {
                count += reqs
                    .iter()
                    .filter(|req| {
                        req.active() && visible.as_ref().is_none_or(|ids| ids.contains(&req.id))
                    })
                    .count();
            }
            v = parent;
        }
        let count = i64::try_from(count).unwrap_or(i64::MAX);
        if count > 0 {
            self.stats.counts.max_redirect = self.stats.counts.max_redirect.max(redirects);
        }
        self.stats.counts.max_req_sets = self.stats.counts.max_req_sets.max(count);
    }

    /// Go's `updateConjunctInfo`: a conjunct gave the vertex a value.
    pub(crate) fn stat_info(&mut self, ctx: &mut NodeCtx, close: CloseCtx) {
        let id = close.def.stat;
        let inherited = self
            .store
            .v(ctx.v)
            .parent
            .filter(|_| self.stats.has(ctx.v, DISJUNCT))
            .and_then(|p| self.stats.infos.get(&p));
        if ctx.stat.infos.is_empty()
            && let Some(ids) = inherited
        {
            ctx.stat.infos.clone_from(ids);
        }
        if ctx.stat.infos.contains(&id) {
            return;
        }
        ctx.stat.infos.push(id);
        if !ctx.stat.counting && inherited.is_none() {
            return;
        }
        self.stat_add_infos(1, ctx.stat.infos.len());
    }

    fn stat_add_infos(&mut self, added: usize, total: usize) {
        let c = &mut self.stats.counts;
        c.conjunct_infos += i64::try_from(added).unwrap_or(i64::MAX);
        c.max_conjunct_infos = c
            .max_conjunct_infos
            .max(i64::try_from(total).unwrap_or(i64::MAX));
    }

    /// Go's `decShared`: once sharing is decided, the references held count as conjuncts
    /// that gave the vertex its value.
    pub(crate) fn stat_shared(&mut self, ctx: &mut NodeCtx) {
        if std::mem::replace(&mut ctx.stat.shared_done, true) {
            return;
        }
        let before = ctx.stat.infos.len();
        for (_, close, ..) in &ctx.shared {
            if !ctx.stat.infos.contains(&close.def.stat) {
                ctx.stat.infos.push(close.def.stat);
            }
        }
        let total = ctx.stat.infos.len();
        if ctx.stat.counting && total > before {
            self.stats.shared.insert(ctx.v, (total - before, total));
        }
    }

    pub(super) fn stat_finalize_sharing(&mut self, v: VertexId) {
        if let Some((added, total)) = self.stats.shared.remove(&v) {
            self.stat_add_infos(added, total);
        }
    }

    /// Keeps the `conjunctInfo` of a vertex within a disjunct for [`Engine::stat_merge_infos`].
    pub(crate) fn stat_keep_infos(&mut self, ctx: &mut NodeCtx) {
        if self.stats.has(ctx.v, DISJUNCT) {
            self.stat_save_resolvers(ctx);
        }
        if self.stat_in_disjunct(ctx.v) {
            let infos = std::mem::take(&mut ctx.stat.infos);
            self.stats.infos.insert(ctx.v, infos);
        }
    }

    /// Go's `mergeCloseInfo(nv, nw)`: the `conjunctInfo` of disjunct `w` that `v` lacks is
    /// added to `v`, for the fields they share too.
    pub(crate) fn stat_merge_infos(&mut self, v: VertexId, w: VertexId) {
        let (v, w) = (self.store.deref(v), self.store.deref(w));
        let theirs = self.stats.infos.get(&w).cloned().unwrap_or_default();
        let mut ours = self.stats.infos.remove(&v).unwrap_or_default();
        for id in &theirs {
            if !ours.contains(id) {
                ours.push(*id);
                self.stat_add_infos(1, theirs.len());
            }
        }
        self.stats.infos.insert(v, ours);
        for wa in self.store.v(w).arcs.clone() {
            let l = self.store.v(wa).label;
            if let Some(va) = self.store.arc(v, l) {
                self.stat_merge_infos(va, wa);
            }
        }
    }

    /// Go's newInlineVertex assigns temporary buffers to the running task.
    pub(super) fn stat_inline(&mut self, v: VertexId) {
        let owner = self
            .parked
            .last()
            .map(|task| task.v)
            .or_else(|| self.running_comp.map(|(w, ..)| w));
        if let Some(owner) = owner {
            self.stats.inline.entry(owner).or_default().push(v);
        }
    }

    /// The binding and its parents must survive until the body reads them.
    /// The inline root has no parent in Go.
    pub(super) fn stat_escape(&mut self, mut v: VertexId) {
        loop {
            let x = self.store.v(v);
            if !x.in_temp || x.status == Status::Final || self.stats.has(v, ESCAPES) {
                return;
            }
            self.stats.set(v, ESCAPES, true);
            if x.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                return;
            }
            let Some(p) = x.parent else { return };
            v = p;
        }
    }

    /// Reclaim a discarded branch and any temporary values owned by its tasks.
    pub(crate) fn stat_free_tree(&mut self, v: VertexId) {
        self.stat_reclaim_tree(v, true);
    }

    fn stat_reclaim_tree(&mut self, root: VertexId, force: bool) {
        let mut todo = vec![(root, force)];
        while let Some((v, force)) = todo.pop() {
            let x = self.store.v(v);
            todo.extend(x.arcs.iter().map(|&a| (a, force)));
            if (!force && x.status != Status::Final)
                || matches!(x.status, Status::Expanding | Status::Finalizing)
            {
                continue;
            }
            if self.stats.has(v, STATE) && x.is_disjunction {
                todo.extend(x.disjuncts().iter().filter_map(|d| match d.value {
                    crate::value::Value::Vertex(w) if self.store.v(w).parent == Some(v) => {
                        Some((w, true))
                    }
                    _ => None,
                }));
            }
            if let Some(inline) = self.stats.inline.remove(&v) {
                todo.extend(inline.into_iter().map(|t| (t, !self.stats.has(t, ESCAPES))));
            }
            self.stat_free(v);
        }
    }

    /// Whether `v` is a disjunct or lies within one, known once for each vertex.
    fn stat_in_disjunct(&mut self, v: VertexId) -> bool {
        let mut end = Some(v);
        let mut r = false;
        while let Some(c) = end {
            if self.stats.has(c, KNOWN) {
                r = self.stats.has(c, IN_DISJUNCT);
                break;
            }
            let x = self.store.v(c);
            end = x.parent;
            if x.has_choices() {
                r = true;
                break;
            }
        }
        // The parent links already hold the path. Stop at the first cached
        // ancestor or just above the disjunct that supplies the answer.
        let mut cur = Some(v);
        while let Some(c) = cur
            && cur != end
        {
            self.stats.set(c, KNOWN, true);
            self.stats.set(c, IN_DISJUNCT, r);
            cur = self.store.v(c).parent;
        }
        r
    }

    /// A concrete read completes a default before releasing its owner.
    /// The guard in reclaimTempBuffers leaves the alternatives in place.
    pub(super) fn stat_retain_choice(&mut self, v: VertexId) {
        self.stats.set(v, RETAINED, true);
    }

    /// Go's `reclaimTempBuffers`, run when `v` is finalized: frees the node contexts of
    /// `v`'s fields, the disjuncts `v` holds, and `v` itself if it is a root. Nothing
    /// within a disjunct is freed: the disjunct is freed as a whole.
    pub(crate) fn stat_reclaim(&mut self, v: VertexId) {
        if self.stats.has(v, STATE) {
            if let Some(inline) = self.stats.inline.remove(&v) {
                for t in inline {
                    self.stat_reclaim_tree(t, !self.stats.has(t, ESCAPES));
                }
            }
            if self.stat_in_disjunct(v) {
                return;
            }
            // `reclaimBaseValueBuffers`: the disjuncts of a disjunction.
            let x = self.store.v(v);
            if x.is_disjunction && !self.stats.has(v, RETAINED) {
                let ds: Vec<VertexId> = x
                    .disjuncts()
                    .iter()
                    .filter_map(|d| match d.value {
                        crate::value::Value::Vertex(w) => Some(w),
                        _ => None,
                    })
                    .collect();
                for d in ds {
                    self.stat_free_tree(d);
                }
            }
            let x = self.store.v(v);
            if x.parent.is_none()
                || self.let_vertices.contains(&v)
                || x.extra.as_ref().is_some_and(|e| e.temp_of.is_some())
            {
                self.stat_free_node(v);
            }
        }
        // clearArcs drops a shared wrapper's own children. The foreign
        // context cannot put their states back on the owner's free list.
        if self.stats.foreign_wrapper == Some(v) {
            for &a in &self.store.v(v).arcs {
                self.stats.set(a, STATE, false);
            }
            return;
        }
        for i in 0..self.store.v(v).arcs.len() {
            let a = self.store.v(v).arcs[i];
            if !self.stats.has(a, STATE) || self.stat_in_disjunct(a) {
                continue;
            }
            self.stat_free_node(a);
        }
    }

    /// Reclaim the original fields of a resolved disjunction. Its surviving
    /// alternative is a forward target, never a member of this arc tree.
    fn stat_free_node(&mut self, v: VertexId) {
        let x = self.store.v(v);
        if x.forward.is_some() && !x.shared {
            self.stat_free_tree(v);
        } else {
            self.stat_free(v);
        }
    }
}
