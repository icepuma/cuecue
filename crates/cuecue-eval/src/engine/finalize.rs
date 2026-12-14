//! Finalization: evaluating a vertex and all its regular arcs, recursively.

use crate::engine::Engine;
use crate::error::Bottom;
use crate::ir::{ArcType, BoundOp};
use crate::store::{Status, VertexId};
use crate::value::Value;

impl Engine {
    /// Go's runChecks. A validator error must not replace the errors of
    /// the fields of an already failed value.
    pub(super) fn run_checks(&mut self, v: VertexId) {
        let x = self.store.v(v);
        if x.constraints().is_empty() || self.fault(v).is_some() || self.kind_conflicted(v) {
            return;
        }
        // The validator receives the vertex, including the source of its scalar.
        let value = Value::Vertex(v);
        let composite = x.is_struct || x.is_list;
        // Scalar bounds are checked during unification. Composite equality
        // requires the fields and elements completed by completeAllArcs.
        let mut errs = Vec::new();
        let mut pending = Vec::new();
        for (c, p) in x.constraints().to_vec() {
            let Value::Validator(vd) = c else {
                if composite && let Value::Bound(op @ (BoundOp::Eq | BoundOp::Ne), rhs, ..) = &c {
                    if let Some(err) = self.invalid_operands(&value, rhs, op.token(), true) {
                        errs.push(err.at(p).primary_if_placed().arc());
                    } else if let Err(b) = self.check_constraint(&value, &c, p) {
                        errs.push(self.constraint_error(v, b, &c, p, &[]).arc());
                    }
                }
                continue;
            };
            // Go's `pkg.Struct` argument completes the vertex with typo checking
            // (`CompleteArcsRecursive`) while the validator is the source.
            if (self.registry.func(vd.func))
                .is_some_and(|f| f.params.first() == Some(&crate::kind::Kind::STRUCT))
            {
                let saved = std::mem::replace(&mut self.validator_src, vd.src);
                self.finish_closedness(v);
                self.validator_src = saved;
            }
            let r = self.run_validator(&vd, &value, &mut pending);
            // The validator may have completed the input and exposed
            // a field error. Keep it just as at entry to run_checks.
            if self.fault(v).is_some() {
                return;
            }
            if let Err(b) = r {
                // Go names the validated vertex, so the error is at its positions.
                let ps = self.node_positions(v);
                errs.push(b.at_all(&ps).arc());
            }
        }
        // Combine errors by severity, including the errors from nested schemas.
        // Value.Validate reports only the errors on the vertex itself.
        if !self.value_validation {
            // Go's OpContext combines nested errors before adding them to
            // the node. Their severity determines the first reported source.
            errs.extend(pending.into_iter().reduce(crate::error::combine));
        }
        for b in errs {
            self.add_err(v, b);
        }
    }

    /// Complete all declared arcs in order. Optional errors stay on their arcs.
    pub(crate) fn finalize(&mut self, v: VertexId) {
        crate::engine::grow_stack(|| self.finalize_inner(v));
    }

    /// Whether `v` is a disjunct or lies within one (Go's `nodeContext.isDisjunct`).
    pub(crate) fn in_disjunct(&self, v: VertexId) -> bool {
        let mut cur = Some(v);
        while let Some(c) = cur {
            let x = self.store.v(c);
            if x.has_choices() {
                return true;
            }
            cur = x.parent;
        }
        false
    }

    /// Go's `Vertex.Bottom` of a finalized vertex: its own error, or the error of a field
    /// it took over (`AddChildError`), with the vertex the error arose in.
    pub(crate) fn fault(&self, v: VertexId) -> Option<(VertexId, std::sync::Arc<Bottom>)> {
        let w = self.store.deref(v);
        let x = self.store.v(w);
        match &x.err {
            Some(e) => Some((v, e.clone())),
            None => x.extra.as_ref().and_then(|e| e.child_err.clone()),
        }
    }

    /// Go's `unifyNode` check: a finalized vertex whose field failed reads as that error
    /// (`AddChildError` made it its `BaseValue`); none before finalization.
    pub(crate) fn finalized_fault(&self, v: VertexId) -> Option<std::sync::Arc<Bottom>> {
        let x = self.store.v(self.store.deref(v));
        if x.status != Status::Final || x.err.is_some() {
            return None;
        }
        x.extra
            .as_ref()
            .and_then(|e| e.child_err.as_ref())
            .map(|(_, b)| b.clone())
    }

    pub(super) fn fatal_child(&self, a: VertexId) -> Option<(VertexId, std::sync::Arc<Bottom>)> {
        if self.store.v(a).arc_type > ArcType::Required {
            return None;
        }
        self.fault(a).filter(|(_, b)| !b.is_incomplete())
    }

    /// Go's `reportFieldMismatch` uses the field value as its primary position.
    fn field_mismatch(&mut self, v: VertexId, a: VertexId) -> Bottom {
        let name = crate::label::quote(&self.store.v(a).label.selector(&self.int));
        let field = self.store.deref(a);
        let x = self.store.v(field);
        let pos = if x.scalar.is_some() {
            self.scalar_positions(field)
        } else if x.is_struct || x.is_list {
            Vec::new()
        } else {
            self.value_pos(field)
        };
        let node = self.store.v(v);
        let inputs = if node.scalar.is_some() {
            self.scalar_positions(v)
        } else {
            self.node_positions(v)
        };
        let value = self.fmt_value(&Value::Vertex(v));
        Bottom::eval(format!("cannot combine regular field {name} with {value}"))
            .at_all(&pos)
            .primary_if_placed()
            .at_all(&inputs)
    }

    fn finalize_inner(&mut self, v: VertexId) {
        self.expand(v);
        let t = self.store.deref(v);
        if t != v
            && let Some(ex) = &mut self.store.vm(v).extra
        {
            ex.scheduled = None;
        }
        // SimplifyValidator can finalize a schema before its owner's
        // regular fields. A reference back to that owner is a cycle in
        // the schema, not a request to run the owner's checks early.
        let comparing = self
            .comparing_validators
            .iter()
            .rev()
            .find_map(|&(owner, src)| (owner == t).then_some(src));
        if t != v
            && self.store.v(v).shared
            && (self.store.v(t).status == Status::Finalizing || comparing.is_some())
        {
            // Go finalizes each shared reference in order. The direct
            // reference back to the active value owns the cycle.
            let mut v = v;
            while let Some(w) = self.store.v(v).forward
                && self.store.v(w).shared
            {
                v = w;
            }
            let b = crate::error::Bottom::new(
                crate::error::ErrCode::StructuralCycle,
                "structural cycle",
            );
            // reportCycleError uses the active expression, if any.
            // Ordinary finalization has no source of its own.
            let source = comparing.unwrap_or(crate::ir::Pos::NONE);
            self.add_err(v, b.at(source).primary_if_placed().arc());
            self.store.vm(v).status = Status::Final;
            return;
        }
        // A shared reference owns the temporary values created by its
        // resolver. Finalizing the target alone would leave them live.
        if v != t {
            self.stat_finalize_sharing(v);
            self.stat_reclaim(v);
        }
        let v = t;
        // A nested read cannot finalize a task while its producer is
        // still running. The enclosing evaluation will finish the field.
        if self.cycle_waits.get(&v).is_some_and(|wait| {
            wait.reads
                .iter()
                .any(|&(w, _)| self.store.v(self.store.deref(w)).status == Status::Expanding)
        }) {
            return;
        }
        if self.store.v(v).status >= Status::Finalizing {
            return;
        }
        if let Err(b) = self.enter() {
            self.add_err(v, b);
            self.store.vm(v).status = Status::Final;
            return;
        }
        let x = self.store.vm(v);
        x.status = Status::Finalizing;
        if let Some(ex) = &mut x.extra {
            ex.scheduled = None;
        }
        self.finish_cycle(v);
        if self
            .store
            .v(v)
            .extra
            .as_ref()
            .is_some_and(|e| e.pending_structural_cycle)
        {
            // Completing a dynamic conjunction may force the cycle while
            // the operand is still the active source.
            let source = self
                .operand_source
                .filter(|(w, _)| *w == v)
                .map_or(crate::ir::Pos::NONE, |(_, pos)| pos);
            self.add_err(
                v,
                Bottom::new(crate::error::ErrCode::StructuralCycle, "structural cycle")
                    .at(source)
                    .primary_if_placed()
                    .arc(),
            );
        }
        self.inherit_requirements(v);
        // Below a structural cycle the fields only repeat it (`[string]: #T` in `#T`).
        let cycle = (self.store.v(v).err.as_ref())
            .is_some_and(|e| e.code == crate::error::ErrCode::StructuralCycle);
        // Go's `n.kind == BottomKind`: the fields of a value whose kinds conflict are not
        // evaluated.
        let conflict = (self.store.v(v).extra.as_ref()).is_some_and(|e| e.kind_conflict);
        // A value that came out a disjunction is its disjuncts, which are finalized already;
        // Go clears such a node's own arcs (`finalizeDisjunctions`).
        let disjunction = self.store.v(v).is_disjunction;
        let (arcs, lets) = if cycle || conflict || disjunction {
            (Vec::new(), Vec::new())
        } else {
            (
                self.store.v(v).arcs.clone(),
                self.store
                    .v(v)
                    .let_arcs()
                    .iter()
                    .map(|l| (l.at, l.id, l.env))
                    .collect(),
            )
        };
        // Go keeps task errors on the node context until unify completes.
        // A recursive selector can complete a non-rooted field before then.
        let x = self.store.vm(v);
        let empty = x.extra.as_ref().is_some_and(|e| e.empty_disjunction);
        let defer_error = !empty && x.in_temp && !arcs.is_empty() && x.err.is_some();
        if defer_error {
            x.extra().pending_error = x.err.take();
        }
        self.field_depth += 1;
        let outer = std::mem::replace(&mut self.field_start, self.parked.len());
        let mut lets = lets.into_iter().peekable();
        let mut mismatches = Vec::new();
        for i in 0..=arcs.len() {
            // Complete let bindings alongside fields. Their own errors do not
            // fault the parent. A MultiLet is evaluated per reference.
            while let Some((_, id, env)) = lets.next_if(|l| l.0 <= i) {
                if let Some(env) = env {
                    let a = self.let_vertex(env, id);
                    self.finalize(a);
                }
            }
            let Some(&a) = arcs.get(i) else { break };
            let at = self.store.v(a).arc_type;
            if at != ArcType::NotPresent {
                self.finalize(a);
                if at <= ArcType::Required
                    && self.store.v(a).label.is_regular()
                    && !self.store.v(v).kind.overlaps(crate::kind::Kind::STRUCT)
                    && self.store.v(v).err.is_none()
                    && self.fault(a).is_none()
                {
                    mismatches.push(self.field_mismatch(v, a));
                }
                // Go's `failsDisjunct`: in a disjunct, a field that fails fails the disjunct,
                // so the remaining fields need no evaluation.
                if self.fatal_child(a).is_some() && self.in_disjunct(v) {
                    break;
                }
            }
        }
        self.field_depth -= 1;
        self.field_start = outer;
        // A field with no declaration leaves the completed value. Keep
        // the let positions relative to the fields that remain.
        let mut removed = Vec::new();
        for (i, &a) in arcs.iter().enumerate() {
            if self.store.v(a).arc_type == ArcType::NotPresent {
                removed.push(i);
                let label = self.store.v(a).label;
                self.store.arc_index.remove(&(v, label));
                if let Some(ex) = &mut self.store.vm(a).extra {
                    ex.scheduled = None;
                }
                self.stat_free_tree(a);
            }
        }
        if !removed.is_empty() {
            let mut fields = std::mem::take(&mut self.store.vm(v).arcs);
            fields.retain(|&a| self.store.v(a).arc_type != ArcType::NotPresent);
            let x = self.store.vm(v);
            x.arcs = fields;
            if let Some(ex) = &mut x.extra {
                for l in &mut ex.let_arcs {
                    l.at -= removed.partition_point(|&i| i < l.at);
                }
            }
        }
        for err in mismatches {
            self.add_err(v, err.arc());
        }
        let x = self.store.vm(v);
        let pending = x.extra.as_mut().and_then(|e| e.pending_error.take());
        let published = empty || (defer_error && pending.is_none());
        if let Some(err) = pending {
            x.err = Some(match x.err.take() {
                Some(own) => crate::error::combine(own, err),
                None => err,
            });
        }
        // Go's AddChildError replaces a closedness error with the next fatal
        // child error. After a disjunct fails, only custom errors still count.
        let mut failures = arcs.iter().filter_map(|&a| self.fatal_child(a));
        if let Some(mut first) = failures.next() {
            if first.1.close_check {
                let failed_disjunct = self.in_disjunct(v);
                for next in failures {
                    if failed_disjunct && next.1.code != crate::error::ErrCode::User {
                        continue;
                    }
                    first = next;
                    if !first.1.close_check {
                        break;
                    }
                }
            }
            // AddChildError sets the base value before unify commits pending
            // task errors. A shallow read may already have committed them.
            let x = self.store.vm(v);
            match x.err.take() {
                Some(mut own) if published => {
                    if own.code > first.1.code {
                        std::sync::Arc::make_mut(&mut own).code = first.1.code;
                    }
                    x.err = Some(own);
                }
                Some(own) => x.err = Some(crate::error::combine(first.1, own)),
                None => x.extra().child_err = Some(first),
            }
        }
        let x = self.store.v(v);
        if x.is_list || x.is_struct {
            self.run_checks(v);
        }
        // Go's `checkTypos` after `completeAllArcs` and `runChecks`; its errors join the
        // vertex's (`AddChildError`). A disjunction is its disjuncts, checked as they are
        // made (`unify` returns at `DerefDisjunct` before it).
        if !disjunction {
            self.finish_closedness(v);
        }
        self.run_post_checks(v);
        self.run_default_checks(v);
        self.store.vm(v).status = Status::Final;
        self.stat_reclaim(v);
        self.leave();
    }

    /// Check and publish field errors together, including when a validator
    /// forces completion before the enclosing vertex has finished.
    pub(crate) fn finish_closedness(&mut self, v: VertexId) {
        self.check_closedness(v);
        let node = self.store.v(v);
        if node.err.as_ref().is_none_or(|b| b.close_check)
            && let Some(ex) = &node.extra
            && let Some(checks) = &ex.checks
            && let Some((a, b)) = checks.close_errs.first()
        {
            // Go's AddChildError keeps the first non-closedness message
            // but adopts the more severe code of a later typo.
            if let Some((_, child)) = &ex.child_err
                && !child.close_check
            {
                let code = b.code;
                if child.code > code
                    && let Some((_, err)) = &mut self.store.vm(v).extra().child_err
                {
                    std::sync::Arc::make_mut(err).code = code;
                }
                return;
            }
            let mut err = b.clone();
            if checks.close_errs.len() > 1 {
                std::sync::Arc::make_mut(&mut err)
                    .children
                    .extend(checks.close_errs.iter().skip(1).map(|(_, b)| b.clone()));
            }
            let failure = (*a, err);
            let x = self.store.vm(v);
            x.err = None;
            x.extra().child_err = Some(failure);
        }
    }
}
