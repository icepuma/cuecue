//! Finalization: evaluating a vertex and all its regular arcs, recursively.

use crate::engine::Engine;
use crate::error::Bottom;
use crate::ir::ArcType;
use crate::store::{Status, VertexId};

impl Engine {
    /// Runs validators on a list or struct once its elements are final
    /// (`[] & list.MinItems(1)`); scalar validators run when the scalar is set.
    fn check_composite_validators(&mut self, v: VertexId) {
        let x = self.store.v(v);
        if x.err.is_some() || !(x.is_list || x.is_struct) {
            return;
        }
        let vds: Vec<_> = x
            .constraints()
            .iter()
            .filter_map(|(c, p)| match c {
                crate::value::Value::Validator(vd) => Some((vd.clone(), *p)),
                _ => None,
            })
            .collect();
        // Go's `runChecks` runs every check on the value, then adds each error.
        let mut errs = Vec::new();
        for (vd, p) in vds {
            // A validator that unifies the value with a schema (`matchN(1, [#x])` embedded in
            // the value) meets itself on that copy: only the outer application checks.
            let key = (vd.func, p);
            if self.validating.contains(&key) {
                continue;
            }
            self.validating.push(key);
            // Go's `pkg.Struct` argument completes the vertex with typo checking
            // (`CompleteArcsRecursive`) while the validator is the source.
            if (self.registry.func(vd.func))
                .is_some_and(|f| f.params.first() == Some(&crate::kind::Kind::STRUCT))
            {
                let saved = std::mem::replace(&mut self.validator_src, vd.src);
                self.check_closedness(v);
                self.validator_src = saved;
            }
            let r = self.run_validator(&vd, &crate::value::Value::Vertex(v));
            self.validating.pop();
            if let Err(b) = r {
                // Go names the validated vertex, so the error is at its positions.
                let ps = self.node_positions(v);
                errs.push(b.at_all(&ps).arc());
            }
        }
        for b in errs {
            self.add_err(v, b);
        }
    }

    /// Fully evaluates `v`: expands it and finalizes every member arc. Optional and required
    /// field constraints are left unevaluated (they are only evaluated when looked up).
    pub(crate) fn finalize(&mut self, v: VertexId) {
        crate::engine::grow_stack(|| self.finalize_inner(v));
    }

    /// Whether `v` is a disjunct or lies within one (Go's `nodeContext.isDisjunct`).
    pub(crate) fn in_disjunct(&self, v: VertexId) -> bool {
        let mut cur = Some(v);
        while let Some(c) = cur {
            let x = self.store.v(c);
            if x.is_disjunct {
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

    fn finalize_inner(&mut self, v: VertexId) {
        self.expand(v);
        let t = self.store.deref(v);
        if t != v && self.store.v(v).shared && self.store.v(t).status == Status::Finalizing {
            // The vertex `v` shares is being finalized above it: `v` lies within its own value
            // (`D: a: T, T: b: D`), a structural cycle.
            self.unshare(v);
            let b = crate::error::Bottom::new(
                crate::error::ErrCode::StructuralCycle,
                "structural cycle",
            );
            // Go's `reportCycleError` while finalizing: no position (`Newf` without a source),
            // and the error is the vertex's own (`Node`), named by its path wherever a value
            // sharing it is reached.
            self.add_err(v, b.arc());
            self.store.vm(v).status = Status::Final;
            return;
        }
        let v = t;
        if self.store.v(v).status >= Status::Finalizing {
            return;
        }
        if self.enter().is_err() {
            return;
        }
        self.store.vm(v).status = Status::Finalizing;
        // Below a structural cycle the fields only repeat it (`[string]: #T` in `#T`).
        let cycle = (self.store.v(v).err.as_ref())
            .is_some_and(|e| e.code == crate::error::ErrCode::StructuralCycle);
        // Go's `n.kind == BottomKind`: the fields of a value whose kinds conflict are not
        // evaluated.
        let conflict = (self.store.v(v).extra.as_ref()).is_some_and(|e| e.kind_conflict);
        // A value that came out a disjunction is its disjuncts, which are finalized already;
        // Go clears such a node's own arcs (`finalizeDisjunctions`).
        let disjunction = self.store.v(v).is_disjunction;
        let arcs = if cycle || conflict || disjunction {
            Vec::new()
        } else {
            self.store.v(v).arcs.clone()
        };
        for &a in &arcs {
            if self.store.v(a).arc_type == ArcType::Member {
                self.finalize(a);
                // Go's `failsDisjunct`: in a disjunct, a field that fails fails the disjunct,
                // so the remaining fields need no evaluation.
                let failed = (self.store.v(self.store.deref(a)).err.as_ref())
                    .is_some_and(|e| !e.is_incomplete());
                if failed && self.in_disjunct(v) {
                    break;
                }
            }
        }
        // Go's `completeAllArcs`: the first fatal error of a field (or required field) that
        // `faultsParent` becomes the error of `v` (`AddChildError`).
        if self.store.v(v).err.is_none() {
            let fault = arcs
                .iter()
                .filter(|&&a| {
                    matches!(
                        self.store.v(a).arc_type,
                        ArcType::Member | ArcType::Required
                    )
                })
                .find_map(|&a| self.fault(a).filter(|(_, b)| !b.is_incomplete()));
            if let Some(f) = fault {
                self.store.vm(v).extra().child_err = Some(f);
            }
        }
        self.check_composite_validators(v);
        // Go's `checkTypos` after `completeAllArcs` and `runChecks`; its errors join the
        // vertex's (`AddChildError`). A disjunction is its disjuncts, checked as they are
        // made (`unify` returns at `DerefDisjunct` before it).
        if !disjunction {
            self.check_closedness(v);
        }
        if self.store.v(v).err.is_none()
            && let Some(f) =
                (self.store.v(v).extra.as_ref()).and_then(|e| e.close_errs.first().cloned())
            && self
                .store
                .v(v)
                .extra
                .as_ref()
                .is_none_or(|e| e.child_err.is_none())
        {
            self.store.vm(v).extra().child_err = Some(f);
        }
        self.run_default_checks(v);
        self.store.vm(v).status = Status::Final;
        self.stat_reclaim(v);
        self.leave();
    }
}
