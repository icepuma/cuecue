//! Structure sharing, ported from Go's evalv3 (`internal/core/adt/share.go`).
//!
//! A reference met while a vertex `v` holds nothing else makes `v` share the vertex `w` it
//! denotes instead of copying `w`'s conjuncts (`shareIfPossible`). `w` is not evaluated then:
//! `v` holds the reference until its conjuncts are all processed. A later reference to the
//! same vertex, or to a definition `w` was already directly unified with, keeps sharing
//! (`addShared`, `sharedClosedBy`); any other conjunct ends it, and the held references are
//! unified in as usual (`unshare`). If sharing survives, `v` forwards to `w`
//! (`finalizeSharing`) and takes its value and field order.
//!
//! This turns reference chains and fan-ins (billion laughs, `deps: [a0, b0]` graphs) from
//! exponential into linear. Sharing is refused where it could change the result: a
//! closedness context on the reference, a target that is not part of the tree (inline values,
//! `let`, disjuncts being evaluated), a descendant, or a vertex that already has fields or an
//! error. A rooted cyclic reference can share an ancestor until finalization.

use super::expr::ReadMode;
use crate::engine::Engine;
use crate::engine::unify::NodeCtx;
use crate::error::{Bottom, ErrCode};
use crate::ir::{ArcType, Decl, ExprId, Ir, StructId};
use crate::store::{CloseCtx, ConjExpr, CycleType, DisjKey, EnvId, Status, VertexId};

impl Engine {
    /// Whether the vertex being expanded can share `w` (Go's `shareIfPossible`).
    pub(crate) fn can_share(&self, ctx: &NodeCtx, w: VertexId, close: CloseCtx) -> bool {
        let v = ctx.v;
        let x = self.store.v(v);
        if ctx.no_share
            || close.scope == crate::store::RefScope::Detached
            || ctx.share.is_some()
            || !x.arcs.is_empty()
            || x.err.is_some()
            || self
                .resolver_error
                .as_ref()
                .is_some_and(|(owner, _)| *owner == v)
        {
            return false;
        }
        // The overlay inherits pending arcs before its resolver runs.
        // Their labels enter the arc list in declaration order.
        if x.has_choices()
            && let Some(p) = x.parent
            && self
                .store
                .v(p)
                .arcs
                .iter()
                .any(|&a| self.store.v(a).arc_type == crate::ir::ArcType::NotPresent)
        {
            return false;
        }
        // Go: a cyclic conjunct is evaluated further, to recognize a structural cycle, in a
        // node that is not rooted.
        if close.is_cyclic() && !self.rooted(v, None) {
            return false;
        }
        // Go: an open value is not shared into a recursively closed node (`#def: sub: reg`), as
        // the node would take its closedness from it; a target closed by a definition, or by
        // a conjunct from or naming one (`closedByConjunct`), may be.
        let t = self.store.deref(w);
        if x.closed_recursive && !self.store.v(t).closed_recursive && !self.closed_by_conjunct(t) {
            return false;
        }
        // Go: sharing a let is not supported.
        !self.let_vertices.contains(&w)
            && !self.let_vertices.contains(&t)
            && (!self.store.v(w).conjuncts.is_empty() || self.store.v(w).selected_disjunct())
            && t != v
            // An expanding ancestor can still acquire fields through
            // this reference. Its field set is fixed during finalization.
            && (!self.is_ancestor(t, v) || (close.is_cyclic() && self.store.v(t).status == Status::Finalizing))
            && !self.is_ancestor(v, t)
            && self.rooted(w, Some(v))
    }

    /// Go's `Vertex.ClosedRecursive`: `v` is a definition, closed by one (a closedness group
    /// closing recursively), or its parent is closed recursively.
    pub(crate) fn closed_recursive(&self, v: VertexId) -> bool {
        let mut cur = Some(v);
        while let Some(x) = cur {
            let vx = self.store.v(x);
            if vx.label.is_def()
                || vx.allowed().iter().any(|a| {
                    !a.open
                        && self.groups.closing(a.group)
                            == crate::engine::closedness::Closing::Recursively
                })
            {
                return true;
            }
            cur = vx.parent;
        }
        false
    }

    /// Go's `Vertex.closedByConjunct`: `v`, not evaluated yet, has a conjunct from a
    /// definition or one directly referring to a definition, which closes it once resolved.
    fn closed_by_conjunct(&self, v: VertexId) -> bool {
        let x = self.store.v(v);
        // An arc-type read has initialized the target even when it
        // leaves its resolver tasks queued for a later read.
        if x.status != Status::Unprocessed
            || x.extra.as_ref().is_some_and(|e| e.scheduled.is_some())
        {
            return false;
        }
        x.conjuncts.iter().any(|c| {
            if c.close.from_def {
                return true;
            }
            // Go's `directExpr`: neither opened nor embedded.
            let ConjExpr::Expr(e) = c.expr else {
                return false;
            };
            if c.close.open || c.close.def.embedding != 0 {
                return false;
            }
            let mut ops = Vec::new();
            self.and_operands(e, &mut ops);
            ops.into_iter().any(|x| self.names_definition(x))
        })
    }

    /// Go's derefSharedDisjunct. A shared disjunct and its target
    /// can have different closedness, so they have distinct identities.
    pub(super) fn sharing_identity(&self, mut v: VertexId) -> VertexId {
        while let Some(next) = self.store.v(v).forward {
            v = next;
            let x = self.store.v(v);
            if x.is_disjunct && x.shared {
                break;
            }
        }
        self.underlying(v)
    }

    /// Whether a reference to `w` keeps the sharing of the vertex being expanded: it denotes
    /// the shared vertex, or a definition that vertex is already an instance of.
    pub(crate) fn keeps_sharing(&mut self, ctx: &NodeCtx, w: VertexId, close: CloseCtx) -> bool {
        let Some(s) = ctx.share else {
            return false;
        };
        // The shared vertex again (Go's `deref(n.node) == deref(arc)`), opened or not.
        if self.sharing_identity(w) == self.sharing_identity(s) {
            return true;
        }
        // A definition closes nothing more than it already did; not so through an opened
        // reference, which the definition re-closes.
        let opened = close.open || ctx.shared.iter().all(|e| e.1.open);
        !opened
            && (self.shared_closed_by(s, w)
                || (close.cycle <= CycleType::Optional
                    && ctx.shared.iter().all(|r| r.1.cycle <= CycleType::Optional)
                    && self.covered_by_union(ctx.v, s, w)))
    }

    /// A final value constrained by A already satisfies A | B when B
    /// rejects one of its members. Only use facts from the completed
    /// alternative. Running another branch here could hide a cycle.
    fn covered_by_union(&self, reader: VertexId, source: VertexId, union: VertexId) -> bool {
        let d = self.store.v(union);
        let Some(root) = d.parent else { return false };
        let [body] = d.conjuncts.as_slice() else {
            return false;
        };
        let ConjExpr::Expr(expr) = body.expr else {
            return false;
        };
        let Ir::Disjunction {
            elems,
            has_defaults: false,
        } = self.prog.ir(expr)
        else {
            return false;
        };
        let s = self.store.v(source);
        if !d.label.is_def()
            || self.store.v(root).parent.is_some()
            || !self.is_ancestor(root, source)
            || !self.is_ancestor(root, reader)
            || body.close.open
            || body.close.def.embedding != 0
            || !s.label.is_regular()
            || s.in_temp
            || s.dynamic_binding
            || s.shared
            || self.store.v(reader).has_choices()
            || self.store.v(reader).in_temp
            || self.choice_depth_cycle(source)
            || self.fault(source).is_some()
        {
            return false;
        }
        let Some(applied) = self.selected_definition(root, source) else {
            return false;
        };
        let value = self.store.v(self.store.deref(source));
        let mut matched = false;
        for &(e, _) in elems {
            let Some((def, other)) = self.closed_struct_definition(root, body.env, e) else {
                return false;
            };
            if def == applied {
                matched = true;
            } else if !value.arcs.iter().any(|&a| {
                let field = self.store.v(a);
                field.arc_type == ArcType::Member
                    && field.label.is_regular()
                    && !self
                        .prog
                        .strukt(other)
                        .decls
                        .iter()
                        .any(|d| matches!(d, Decl::Field { label, .. } if *label == field.label))
            }) {
                return false;
            }
        }
        matched && self.stable_shared_data(source)
    }

    /// A shared value has one diagnostic path and one export order. Incomplete
    /// data needs a diagnostic at each use. Replaying a definition can also
    /// change the order when the literals disagree about the fields.
    fn stable_shared_data(&self, source: VertexId) -> bool {
        let mut pending = vec![source];
        let mut seen = crate::hash::FxSet::default();
        while let Some(arc) = pending.pop() {
            let v = self.store.deref(arc);
            if !seen.insert(v) {
                continue;
            }
            let x = self.store.v(v);
            if x.status != Status::Final || x.err.is_some() || x.is_disjunction {
                return false;
            }
            if x.scalar
                .as_ref()
                .is_some_and(crate::value::Value::is_concrete_scalar)
            {
                continue;
            }
            if !(x.is_struct || Self::fixed_length_list(x)) {
                return false;
            }
            for &a in &x.arcs {
                let field = self.store.v(a);
                if field.label.is_data() {
                    match field.arc_type {
                        ArcType::Required => return false,
                        ArcType::Member => pending.push(a),
                        _ => {}
                    }
                }
            }
            if x.is_struct
                && let Some(extra) = &x.extra
            {
                for record in &extra.structs {
                    let mut arcs = x.arcs.iter();
                    for d in &self.prog.strukt(record.sid).decls {
                        let Decl::Field { label, .. } = d else {
                            return false;
                        };
                        if !arcs.any(|&a| self.store.v(a).label == *label) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// Identify the selected definition by its lexical binding. A matching
    /// label alone would also admit shadowed or opened definitions.
    fn selected_definition(&self, root: VertexId, source: VertexId) -> Option<VertexId> {
        let s = self.store.v(source);
        let value = self.store.v(s.forward?);
        let extra = value.extra.as_ref()?;
        if value.status != Status::Final
            || value.parent != Some(source)
            || !value.is_disjunct
            || value.forward.is_some()
            || !extra.typos_checked
        {
            return None;
        }
        let &[(DisjKey::Expr(choice, 0), index)] = extra.choices.as_slice() else {
            return None;
        };
        let Ir::Disjunction {
            elems,
            has_defaults: false,
        } = self.prog.ir(choice)
        else {
            return None;
        };
        let &(selected, _) = elems.get(index as usize)?;
        let c = s
            .conjuncts
            .iter()
            .find(|c| matches!(c.expr, ConjExpr::Expr(e) if e == choice))?;
        if c.close.open || c.close.def.embedding != 0 || c.close.cycle > CycleType::Optional {
            return None;
        }
        let (def, lit) = self.closed_struct_definition(root, c.env, selected)?;
        extra
            .structs
            .iter()
            .any(|r| r.sid == lit && r.from_def)
            .then_some(def)
    }

    /// Resolve without starting tasks. With only fixed field declarations,
    /// a missing label cannot be supplied by a pattern or an embedding.
    fn closed_struct_definition(
        &self,
        root: VertexId,
        env: EnvId,
        e: ExprId,
    ) -> Option<(VertexId, StructId)> {
        let Ir::FieldRef { up, label } = *self.prog.ir(e) else {
            return None;
        };
        if !label.is_def() || self.store.env(self.env_up(env, up)).vertex != root {
            return None;
        }
        let def = self.store.arc(root, label)?;
        let [c] = self.store.v(def).conjuncts.as_slice() else {
            return None;
        };
        let ConjExpr::Expr(x) = c.expr else {
            return None;
        };
        let Ir::Struct(id) = *self.prog.ir(x) else {
            return None;
        };
        (!c.close.open
            && c.close.def.embedding == 0
            && self
                .prog
                .strukt(id)
                .decls
                .iter()
                .all(|d| matches!(d, Decl::Field { .. })))
        .then_some((def, id))
    }

    /// Whether `v`, or a vertex it shares, shares through an opened reference, stopping at
    /// one sharing a definition (Go's `Vertex.sharesOpened`). A reference to it is opened:
    /// it denotes `v` itself, not the vertex shared.
    pub(crate) fn shares_opened(&self, mut v: VertexId) -> bool {
        loop {
            let x = self.store.v(v);
            // The sole remaining disjunct also forwards to a vertex, even
            // when the parent does not share it directly.
            if x.closed_shared {
                return false;
            }
            if x.opened_shared {
                return true;
            }
            match x.forward {
                Some(f) => v = f,
                None => return false,
            }
        }
    }

    /// Whether `e` refers to a definition or into one (Go's `IsDef`).
    pub(crate) fn names_definition(&self, e: ExprId) -> bool {
        match self.prog.ir(e) {
            Ir::FieldRef { label, .. } => label.is_def(),
            Ir::Selector { x, label } => label.is_def() || self.names_definition(*x),
            Ir::Index { x, .. } => self.names_definition(*x),
            _ => false,
        }
    }

    /// Ends sharing for the vertex being expanded: no later reference shares, and the held
    /// ones are unified in (Go's `unshare`).
    pub(crate) fn unshare_ctx(&mut self, ctx: &mut NodeCtx) {
        ctx.no_share = true;
        if ctx.share.is_none() {
            return;
        }
        self.stat_shared(ctx);
        self.stat_finalize_sharing(ctx.v);
        ctx.share = None;
        for (w, close, pos, chain) in std::mem::take(&mut ctx.shared) {
            if self.unified_before(ctx, w, close) {
                continue;
            }
            // The held reference belongs to its original resolution chain.
            // A sibling that ends sharing can itself be copying the same vertex.
            let outer = std::mem::replace(&mut self.copying, chain);
            self.copy_vertex(ctx, w, close, pos);
            self.copying = outer;
        }
    }

    /// Whether a term of the disjunction `e` is a reference, possibly in a conjunction (Go's
    /// `hasResolver`).
    fn has_resolver(&self, e: ExprId) -> bool {
        let Ir::Disjunction { elems, .. } = self.prog.ir(e) else {
            return false;
        };
        elems.iter().any(|&(t, _)| {
            let mut ops = Vec::new();
            self.and_operands(t, &mut ops);
            ops.iter().any(|&x| {
                matches!(
                    self.prog.ir(x),
                    Ir::FieldRef { .. } | Ir::Selector { .. } | Ir::Index { .. } | Ir::Import(_)
                )
            })
        })
    }

    /// Whether the shared vertex holds a value that is not a disjunction, finalizing it to know
    /// (Go's `sharesSingleValue`).
    pub(super) fn keep_disjunct_share(
        &mut self,
        ctx: &NodeCtx,
        e: ExprId,
        close: CloseCtx,
    ) -> bool {
        let Some(w) = ctx.share else {
            return false;
        };
        if !self.has_resolver(e) {
            return false;
        }
        // A cyclic share can still depend on this node. Go leaves it
        // to finalizeSharing. Otherwise the scheduling resolver is active
        // while the target is finalized.
        if ctx
            .shared
            .iter()
            .all(|s| s.1.cycle == crate::store::CycleType::No)
        {
            let outer = self.sharing_source;
            if close.refs.0 != 0 {
                self.sharing_source = self.prog.pos(self.refs[close.refs.0 as usize].x);
            }
            self.finalize(w);
            self.sharing_source = outer;
        }
        let t = self.store.deref(w);
        self.store.v(t).status == Status::Final && !self.store.v(t).is_disjunction
    }

    pub(super) fn choice_depth_cycle(&self, arc: VertexId) -> bool {
        self.disjunct_of
            .get(&arc)
            .and_then(|ds| ds.last())
            .is_some_and(|&(_, depth)| depth != 0 && depth < self.field_depth)
    }

    /// A field can refer to an active task through an inline argument
    /// without being its child in the declaration tree.
    pub(super) fn active_field_ancestor(&self, arc: VertexId) -> bool {
        self.store.v(arc).status == Status::Expanding
            && self
                .parked
                .iter()
                .take(self.field_start)
                .any(|c| c.v == arc)
    }

    /// Go's hasDepthCycle compares the active node with the task that
    /// started the current field. A choice keeps its owner active.
    fn has_depth_cycle(&self, arc: VertexId) -> bool {
        self.active_field_ancestor(arc)
            || (self.store.v(arc).status == Status::Expanding && self.choice_depth_cycle(arc))
    }

    /// Go's sharedTargetHasInProgressCycle. A ready resolver can lead
    /// back to the outer evaluation. Reject this reference before running
    /// the task, so the target can still resolve after the choice is made.
    fn shared_target_has_cycle(&mut self, w: VertexId) -> bool {
        if self.disjunct_of.is_empty() && self.field_start == 0 {
            return false;
        }
        self.schedule_arc(w);
        let Some((_, pending)) = self
            .store
            .v(w)
            .extra
            .as_ref()
            .and_then(|x| x.scheduled.as_ref())
        else {
            return false;
        };
        let ready: Vec<_> = pending
            .queue
            .iter()
            .filter_map(|task| {
                let super::sched::Task::Expr { e, env, .. } = *task else {
                    return None;
                };
                (!matches!(self.prog.ir(e), Ir::List { .. }) && !self.is_task(e))
                    .then_some((e, env))
            })
            .collect();
        ready.into_iter().any(|(e, env)| {
            let Ok(Some(arc)) = self.resolve_ref(e, env, None) else {
                return false;
            };
            self.has_depth_cycle(self.store.deref_non_disjunct(arc))
        })
    }

    /// Makes the vertex being expanded forward to the vertex it shares, if it still does
    /// (Go's `finalizeSharing`); reports whether it did. A vertex with disjunctions takes its
    /// value from its disjuncts, which share on their own (Go's `dropSharing`).
    pub(super) fn finish_sharing(&mut self, ctx: &mut NodeCtx, mode: Option<ReadMode>) -> bool {
        let Some(w) = ctx.share else {
            return false;
        };
        let v = ctx.v;
        self.stat_shared(ctx);
        if !ctx.disjunctions.is_empty() || self.store.v(v).err.is_some() {
            self.stat_finalize_sharing(v);
        }
        if !ctx.disjunctions.is_empty() {
            ctx.share = None;
            ctx.shared.clear();
            return false;
        }
        if self.store.v(v).err.is_some() {
            // An error trumps sharing.
            ctx.share = None;
            return false;
        }
        // A vertex that gained fields of its own while holding the reference no longer shares:
        // the held reference is unified in after what came after it, as Go's `unshare` does.
        if !self.store.v(v).arcs.is_empty() {
            self.unshare_ctx(ctx);
            self.drain(ctx);
            self.run_tasks(ctx);
            self.finish_pending(ctx);
            return false;
        }
        // Go's `share` and `addShared`: opened while every reference shared opened it; closed by
        // one that is not opened and names a definition.
        let opened = ctx.shared.iter().all(|e| e.1.open);
        let closed = ctx.shared.iter().any(|e| {
            !e.1.open
                && (self.store.v(e.0).label.is_def()
                    || e.1.via.is_some_and(|x| self.names_definition(x)))
        });
        let vx = self.store.vm(v);
        ctx.closed_before_share = vx.closed_recursive;
        vx.forward = Some(w);
        vx.shared = true;
        vx.opened_shared = opened;
        vx.closed_shared = closed;
        vx.closed_recursive |= closed;
        vx.status = Status::Expanded;
        // Go's `processRef` goes on to the vertex shared: a lookup counts for it too.
        let looked_up = vx.extra.as_ref().is_some_and(|e| e.looked_up);
        let t = self.store.deref(w);
        if looked_up && self.store.v(t).status < Status::Expanded {
            self.store.vm(t).extra().looked_up = true;
        }
        // A field may refer back through a chain of aliases to an active
        // task at a shallower depth, even outside the lexical parent chain.
        // Go already unifies NoCycle references before finalizeSharing.
        let deferred = ctx
            .shared
            .iter()
            .any(|s| s.1.cycle != crate::store::CycleType::No);
        if self.has_depth_cycle(t) || (deferred && self.shared_target_has_cycle(t)) {
            let b = Bottom::new(ErrCode::StructuralCycle, "structural cycle")
                .at(self.builtin_source)
                .primary_if_placed();
            self.add_err(v, b.arc());
            return true;
        }
        // processRef follows a shared target with the same requirements
        // as the alias. A stronger read would start unrelated producers.
        self.expand_to(
            w,
            mode.filter(|m| {
                matches!(
                    m,
                    ReadMode::ErrorArgument | ReadMode::Selector | ReadMode::ForSource
                )
            }),
        );
        // Keep the link while the ancestor completes its fields. Otherwise
        // break the cycle here before a reader walks back into its own value.
        let t = self.store.deref(v);
        if self.store.v(v).shared
            && self.is_ancestor(t, v)
            && self.store.v(t).status != Status::Finalizing
        {
            let b = Bottom::new(ErrCode::StructuralCycle, "structural cycle");
            self.add_err(v, b.arc());
        }
        true
    }

    /// Whether the vertex `s` holds a direct conjunct referring to the definition `d`, so that
    /// it already is an instance of it (Go's `sharedClosedBy`).
    fn shared_closed_by(&mut self, s: VertexId, d: VertexId) -> bool {
        if !self.store.v(d).label.is_def() {
            return false;
        }
        for c in self.store.v(s).conjuncts.clone() {
            let ConjExpr::Expr(e) = c.expr else {
                continue;
            };
            if c.close.open || c.close.def.embedding != 0 {
                continue;
            }
            let mut ops = Vec::new();
            self.and_operands(e, &mut ops);
            for x in ops {
                if self.names_definition(x)
                    && let Ok(Some(t)) = self.resolve(x, c.env)
                    && self.sharing_identity(t) == self.sharing_identity(d)
                {
                    return true;
                }
            }
        }
        false
    }

    /// The operands of a conjunction `e`, descending into nested conjunctions, or `e` itself.
    pub(super) fn and_operands(&self, e: ExprId, out: &mut Vec<ExprId>) {
        match self.prog.ir(e) {
            Ir::Unify(x, y) => {
                let (x, y) = (*x, *y);
                self.and_operands(x, out);
                self.and_operands(y, out);
            }
            _ => out.push(e),
        }
    }

    /// Makes a shared vertex stand for itself again, so an error can be recorded on it (the
    /// vertex it shares is not wrong).
    pub(crate) fn unshare(&mut self, v: VertexId) {
        self.stat_finalize_sharing(v);
        let vx = self.store.vm(v);
        if vx.shared {
            vx.shared = false;
            vx.forward = None;
            vx.opened_shared = false;
            vx.closed_shared = false;
        }
    }

    /// Whether `w` is a node of a package's value tree: not a temporary, `let` or a disjunct
    /// that is not (yet) the value of its field. A reader inside the same
    /// disjunct shares its view of the package.
    pub(super) fn rooted(&self, w: VertexId, reader: Option<VertexId>) -> bool {
        let mut c = w;
        loop {
            let x = self.store.v(c);
            match x.parent {
                None => {
                    // CompileBytes creates a file root without a package entry.
                    return x.extra.as_ref().is_some_and(|e| e.host_root)
                        || self.pkgs.iter().any(|p| p.root == Some(c))
                        || matches!(x.conjuncts.as_slice(), [conj] if matches!(conj.expr,ConjExpr::Expr(e) if self.prog.file_lits.contains(&e)));
                }
                Some(p) => {
                    if x.is_disjunct
                        && (x.in_temp || !self.let_vertices.contains(&c))
                        && !x.has_choices()
                        && self.store.deref(p) != self.store.deref(c)
                        && (x.in_temp || !reader.is_some_and(|v| self.is_ancestor(c, v)))
                    {
                        return false;
                    }
                    c = p;
                }
            }
        }
    }
}
