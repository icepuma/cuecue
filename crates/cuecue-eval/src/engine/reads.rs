//! Top-level reads observed during evaluation. Recording never forces a lookup.

use std::collections::{BTreeMap, BTreeSet};

use super::Engine;
use crate::ir::{Decl, ExprId, Ir, ListElem};
use crate::store::{ConjExpr, EnvId, KindExpr, Status, Store};
use crate::value::Value;
use crate::{Label, Runtime, VertexId};

/// Dependencies for one evaluation. Labels belong to the runtime that recorded them.
/// `None` on either side denotes the package itself, e.g. a top-level comprehension
/// or an iteration over all fields of the root.
#[derive(Clone, Debug, Default)]
pub struct FieldReads {
    // Only a recording covering the full evaluation can be used for reuse.
    recorded: Option<VertexId>,
    // A cached result would hide intermediate values from a tighter budget.
    size_limits: crate::SizeLimits,
    reused_fields: BTreeSet<Label>,
    // Inactive comprehension branches still reserve positions in field order.
    reserved: BTreeSet<Label>,
    readers: BTreeMap<Option<Label>, BTreeSet<Option<Label>>>,
}

impl FieldReads {
    /// Top-level fields whose evaluation consumed a saved expression result.
    pub fn reused_fields(&self) -> impl Iterator<Item = Label> + '_ {
        self.reused_fields.iter().copied()
    }

    /// Direct inputs of a field or of package-level tasks. Missing fields count as reads.
    pub fn inputs(&self, reader: Option<Label>) -> impl Iterator<Item = Option<Label>> {
        self.readers
            .iter()
            .filter_map(move |(&input, readers)| readers.contains(&reader).then_some(input))
    }

    /// Changed labels and every field that depends on them, directly or indirectly.
    /// Returns `None` if a package-level task needs to run again. Changes outside
    /// individual fields (e.g. new imports or top-level embeddings) already require
    /// a package rebuild and cannot be decided from this graph.
    pub fn affected(&self, changed: impl IntoIterator<Item = Label>) -> Option<BTreeSet<Label>> {
        let mut affected: BTreeSet<_> = changed.into_iter().collect();
        if !affected.is_empty() && self.propagate(&mut affected) {
            return None;
        }
        Some(affected)
    }

    // Return whether package-level tasks depend on the change. Declaration
    // reuse already reruns these tasks when expanding the new root.
    fn propagate(&self, affected: &mut BTreeSet<Label>) -> bool {
        let mut root_affected = false;
        let mut work: Vec<_> = affected.iter().copied().map(Some).collect();
        // A field that read the entire root depends even on newly added labels.
        work.push(None);
        while let Some(input) = work.pop() {
            if let Some(readers) = self.readers.get(&input) {
                for &reader in readers {
                    let Some(label) = reader else {
                        root_affected = true;
                        continue;
                    };
                    if affected.insert(label) {
                        work.push(reader);
                    }
                }
            }
        }
        root_affected
    }
}

#[derive(Clone, Debug)]
pub(super) struct Tracking {
    root: VertexId,
    // Outer None means no task is running (a host lookup).
    reader: Option<Option<Label>>,
    reads: FieldReads,
    tasks: crate::hash::FxMap<(VertexId, ExprId, EnvId), (Label, Value)>,
}

impl Runtime {
    /// Start a new recording for a fresh root before evaluating it. Previously
    /// evaluated fields are not replayed. A new recording replaces the old one.
    pub fn begin_field_tracking(&mut self, root: VertexId) {
        self.eng.tracking = Some(Box::new(Tracking {
            root,
            reader: None,
            tasks: crate::hash::FxMap::default(),
            reads: FieldReads {
                size_limits: self.eng.size_limits,
                recorded: (self.eng.store.v(root).status == Status::Unprocessed).then_some(root),
                ..FieldReads::default()
            },
        }));
    }

    /// Stop recording and return the observed reads, if recording was enabled.
    pub fn finish_field_tracking(&mut self) -> Option<FieldReads> {
        let mut t = self.eng.tracking.take()?;
        if self.eng.store.v(t.root).status != Status::Final {
            t.reads.recorded = None;
        }
        Some(t.reads)
    }

    /// Reuse completed fields from a previous evaluation in this runtime. Call
    /// after [`Self::begin_field_tracking`] and before evaluating the new root.
    /// Returns the labels that did not have to run again.
    ///
    /// The caller must report every changed declaration, including additions
    /// and removals. A change to package scope, imports, tags, language version
    /// or name resolution requires a fresh evaluation instead.
    pub fn reuse_fields(
        &mut self,
        previous_root: VertexId,
        root: VertexId,
        previous: &FieldReads,
        changed: impl IntoIterator<Item = Label>,
    ) -> BTreeSet<Label> {
        if !self.can_reuse(previous_root, root, previous)
            || !self.eng.static_fields(previous_root)
            || !self.eng.static_fields(root)
        {
            return BTreeSet::new();
        }
        let Some(affected) = previous.affected(changed) else {
            return BTreeSet::new();
        };
        self.eng.expand(root);
        self.reuse_unaffected(previous_root, root, previous, &affected)
    }

    /// Pass one flag per field, let or comprehension in file order, including patterns.
    /// Headers and bindings must be unchanged. Recompute dynamic keys before
    /// deciding which field values and readers are still valid. Read the actual
    /// hits from [`FieldReads::reused_fields`] after finalization.
    pub fn reuse_declarations(
        &mut self,
        previous_root: VertexId,
        root: VertexId,
        previous: &FieldReads,
        flags: &[bool],
    ) {
        if !self.can_reuse(previous_root, root, previous) {
            return;
        }
        let mut generated = BTreeSet::new();
        let Some(before) = self.eng.field_labels(previous_root, &mut generated) else {
            return;
        };
        // A key can move onto a static label or exchange labels with another producer.
        self.eng.expand(root);
        let Some(after) = self.eng.field_labels(root, &mut generated) else {
            return;
        };
        if before.len() != flags.len() || after.len() != flags.len() {
            return;
        }
        let mut changed = BTreeSet::new();
        for ((old, new), &edited) in before.into_iter().zip(after).zip(flags) {
            if old != new || edited {
                changed.extend(old);
                changed.extend(new);
            }
        }
        // A comprehension can emit the same key with a different value,
        // iteration binding or number of conjuncts. Check both generations.
        if flags.contains(&true) || !changed.is_empty() {
            changed.extend(generated);
            changed.extend(&previous.reserved);
            if let Some(t) = &self.eng.tracking {
                changed.extend(&t.reads.reserved);
            }
            // Even a pattern with no current matches can change a reader
            // that unifies the package with additional fields.
            previous.propagate(&mut changed);
        }
        self.reuse_unaffected(previous_root, root, previous, &changed);
    }

    fn can_reuse(&self, previous_root: VertexId, root: VertexId, previous: &FieldReads) -> bool {
        previous.recorded == Some(previous_root)
            && previous.size_limits == self.eng.size_limits
            && self
                .eng
                .tracking
                .as_ref()
                .is_some_and(|t| t.reads.recorded == Some(root))
            && self.eng.store.v(root).status == Status::Unprocessed
    }

    fn reuse_unaffected(
        &mut self,
        previous_root: VertexId,
        root: VertexId,
        previous: &FieldReads,
        affected: &BTreeSet<Label>,
    ) -> BTreeSet<Label> {
        let eng = &mut self.eng;
        let mut reused = BTreeSet::new();
        for i in 0..eng.store.v(root).arcs.len() {
            let field = eng.store.v(root).arcs[i];
            let label = eng.store.v(field).label;
            if !affected.contains(&label)
                && let Some(old) = eng.store.arc(previous_root, label)
                && eng.reuse_field(old, field)
            {
                reused.insert(label);
            }
        }
        // A reused leaf may be the only consumer of a let chain. Preserve
        // dependencies of unchanged bindings even when nothing forces them.
        if let Some(t) = &mut eng.tracking {
            t.reads.reused_fields.extend(&reused);
            for (&input, readers) in &previous.readers {
                for &label in readers.iter().flatten() {
                    if !affected.contains(&label) {
                        t.reads
                            .readers
                            .entry(input)
                            .or_default()
                            .insert(Some(label));
                    }
                }
            }
        }
        reused
    }
}

impl Tracking {
    // Map a nested vertex to its top-level label. Disjunction overlays are
    // transparent. Let vertices have their own labels, separate from list indices.
    fn field(&self, store: &Store, mut v: VertexId) -> Option<Option<Label>> {
        // An inline expression runs for its caller. Its child labels are
        // ephemeral and cannot serve as dependency keys in the next build.
        if store.v(v).in_temp {
            return None;
        }
        let mut field = None;
        while v != self.root {
            let node = store.v(v);
            if let Some(label) = node.extra.as_ref().and_then(|e| e.let_label) {
                field = Some(label);
            } else if !node.is_disjunct {
                field = Some(node.label);
            } else if node.parent == Some(self.root) {
                // A function or try expression has an anonymous frame.
                return None;
            }
            v = node.parent?;
        }
        Some(field)
    }
}

impl Engine {
    // A recording that spans two budgets cannot certify intermediate sizes
    // under either one, even if the original budget is later restored.
    pub(crate) fn invalidate_field_tracking(&mut self) {
        if let Some(t) = &mut self.tracking {
            t.reads.recorded = None;
            t.tasks.clear();
        }
    }

    // A root producer, pattern or embedding can change fields other than
    // the one whose declaration changed.
    fn static_fields(&self, root: VertexId) -> bool {
        self.store.v(root).conjuncts.iter().all(|c| {
            let ConjExpr::Expr(e) = c.expr else {
                return false;
            };
            let Ir::Struct(sid) = self.prog.ir(e) else {
                return false;
            };
            !self.prog.struct_lets.contains_key(sid)
                && self
                    .prog
                    .strukt(*sid)
                    .decls
                    .iter()
                    .all(|d| matches!(d, Decl::Field { .. }))
        })
    }

    // Use compiled labels, including NFC-normalized literals and hidden names.
    // A dynamic field's value expression identifies the arc it produced.
    // A deferred key has no arc yet, so the mapping is incomplete.
    fn field_labels(
        &mut self,
        root: VertexId,
        generated: &mut BTreeSet<Label>,
    ) -> Option<Vec<Option<Label>>> {
        let node = self.store.v(root);
        if !node.fields_known
            || node.has_deferred_tasks()
            || node.extra.as_ref().is_some_and(|x| x.scheduled.is_some())
            || node.is_disjunction
            || node
                .comps()
                .is_some_and(|c| !c.active.is_empty() || !c.blocked.is_empty())
        {
            return None;
        }
        let mut labels = Vec::new();
        let mut direct = crate::hash::FxSet::default();
        for c in &node.conjuncts {
            let ConjExpr::Expr(e) = c.expr else {
                return None;
            };
            let Ir::Struct(sid) = self.prog.ir(e) else {
                return None;
            };
            let mut lets = self.prog.struct_lets(*sid).iter().peekable();
            let decls = &self.prog.strukt(*sid).decls;
            for index in 0..=decls.len() {
                while let Some(&(_, id)) = lets.next_if(|(at, _)| *at as usize == index) {
                    labels.push(Some(Label::ident(
                        &mut self.int,
                        self.prog.let_name(id),
                        "",
                    )));
                }
                let Some(d) = decls.get(index) else { break };
                let (label, value) = match d {
                    Decl::Field { label, value, .. } => (*label, *value),
                    Decl::Dynamic { value, .. } => {
                        let label = node.arcs.iter().find_map(|&id| {
                            let arc = self.store.v(id);
                            arc.conjuncts
                                .iter()
                                .any(|c| matches!(c.expr, ConjExpr::Expr(x) if x == *value))
                                .then_some(arc.label)
                        })?;
                        (label, *value)
                    }
                    Decl::Pattern { .. } | Decl::Comprehension(_) => {
                        labels.push(None);
                        continue;
                    }
                    _ => return None,
                };
                direct.insert(value);
                labels.push(Some(label));
            }
        }
        if labels.contains(&None) {
            // Pattern and comprehension contributions are attached to the
            // destination arc even when a regular field already declared it.
            for &id in &node.arcs {
                let arc = self.store.v(id);
                if arc
                    .conjuncts
                    .iter()
                    .any(|c| !matches!(c.expr, ConjExpr::Expr(x) if direct.contains(&x)))
                {
                    generated.insert(arc.label);
                }
            }
        }
        Some(labels)
    }

    fn static_container(&self, v: VertexId) -> bool {
        if let [c] = self.store.v(v).conjuncts.as_slice()
            && let ConjExpr::Expr(e) = c.expr
            && let Ir::List { elems, .. } = self.prog.ir(e)
        {
            return elems.iter().all(|item| matches!(item, ListElem::Expr(_)));
        }
        self.static_fields(v)
    }

    // Follow lexical references without running tasks. Only a single
    // declaration identifies its source unambiguously in both generations.
    fn source_binding(&self, expr: ExprId, env: EnvId) -> Option<(ExprId, EnvId)> {
        match *self.prog.ir(expr) {
            Ir::FieldRef { up, label } => {
                let scope = self.store.env(self.env_up(env, up)).vertex;
                let arc = self.store.arc(self.store.deref(scope), label)?;
                let [c] = self.store.v(arc).conjuncts.as_slice() else {
                    return None;
                };
                let ConjExpr::Expr(x) = c.expr else {
                    return None;
                };
                Some((x, c.env))
            }
            Ir::LetRef { up, id } => Some((self.prog.let_expr(id), self.env_up(env, up))),
            _ => None,
        }
    }

    // Follow the same syntax in the new generation, including the exact
    // selected alternative when two literals have the same numeric value.
    fn remap_source(
        &self,
        old: (ExprId, EnvId),
        new: (ExprId, EnvId),
        supplied: impl Fn(ExprId) -> bool,
    ) -> Option<ExprId> {
        let mut work = vec![(old, new)];
        let mut seen = crate::hash::FxSet::default();
        while let Some(((x, from), (y, to))) = work.pop() {
            if supplied(x) {
                return Some(y);
            }
            match (self.prog.ir(x), self.prog.ir(y)) {
                (Ir::Unary { x: a, .. }, Ir::Unary { x: b, .. }) => {
                    work.push(((*a, from), (*b, to)));
                }
                (Ir::Unify(a, b), Ir::Unify(c, d)) => {
                    work.push(((*a, from), (*c, to)));
                    work.push(((*b, from), (*d, to)));
                }
                (Ir::Disjunction { elems: a, .. }, Ir::Disjunction { elems: b, .. })
                    if a.len() == b.len() =>
                {
                    work.extend(a.iter().zip(b).map(|(a, b)| ((a.0, from), (b.0, to))));
                }
                _ if seen.insert((x, from))
                    && let Some(a) = self.source_binding(x, from)
                    && let Some(b) = self.source_binding(y, to) =>
                {
                    work.push((a, b));
                }
                _ => {}
            }
        }
        None
    }

    // Rebuild containers in the new generation so that environments, closure
    // groups and positions stay local. Expanding static declarations creates
    // arcs without running the leaf expressions. Finalization still checks
    // the whole container, including any leaves we could not reuse.
    fn reuse_field(&mut self, old: VertexId, field: VertexId) -> bool {
        let src = self.store.v(old);
        let dst = self.store.v(field);
        if src.status != Status::Final
            || dst.status != Status::Unprocessed
            || src.arc_type != dst.arc_type
            || src.forward.is_some()
            || self.fault(old).is_some()
            || src.is_disjunction
        {
            return false;
        }
        if src.is_struct || src.is_list {
            if src.arcs.is_empty() || !self.static_container(old) || !self.static_container(field) {
                return false;
            }
            self.expand(field);
            let mut reused = false;
            for i in 0..self.store.v(field).arcs.len() {
                let child = self.store.v(field).arcs[i];
                if let Some(prior) = self.store.arc(old, self.store.v(child).label) {
                    reused |= super::grow_stack(|| self.reuse_field(prior, child));
                }
            }
            return reused;
        }
        // A direct scalar has one contributor. A constrained scalar must
        // still run the scheduler, including its late checks.
        let ([from], [to]) = (src.conjuncts.as_slice(), dst.conjuncts.as_slice()) else {
            self.prepare_constrained_task(old, field);
            return false;
        };
        let (ConjExpr::Expr(x), ConjExpr::Expr(y)) = (&from.expr, &to.expr) else {
            return false;
        };
        if !src.constraints().is_empty() || matches!(self.prog.ir(*x), Ir::Unify(..)) {
            self.prepare_constrained_task(old, field);
            return false;
        }
        let Some(
            value
            @ (Value::Null | Value::Bool(_) | Value::Num(_) | Value::Str(_) | Value::Bytes(_)),
        ) = &src.scalar
        else {
            return false;
        };
        if src.kind_expr != KindExpr::Scalar
            || src.pos != [src.scalar_pos]
            || src.kind_pos != src.scalar_pos
            || src.kind_def != from.close.def.id
            || src.scalar_def != from.close.def.id
        {
            return false;
        }
        let literal = if let Some(lit) = src.extra.as_ref().and_then(|extra| extra.literal) {
            let Some(mapped) = self.remap_source((*x, from.env), (*y, to.env), |e| e == lit) else {
                return false;
            };
            Some((lit, mapped))
        } else {
            None
        };
        let pos = if src.scalar_pos == self.prog.pos(*x) {
            self.prog.pos(*y)
        } else if let Some((lit, mapped)) = literal
            && src.scalar_pos == self.prog.pos(lit)
        {
            self.prog.pos(mapped)
        } else {
            return false;
        };
        let known = src.fields_known;
        self.meet(field, value.clone(), pos, to.close.def.id);
        if self.stop_reason().is_some() {
            return false;
        }
        let fresh = self.store.vm(field);
        if let Some((_, mapped)) = literal {
            fresh.extra().literal = Some(mapped);
        }
        fresh.fields_known = known;
        fresh.status = Status::Final;
        true
    }

    fn saved_term(
        &self,
        value: &Value,
        (x, from): (ExprId, EnvId),
        (y, to): (ExprId, EnvId),
        same_definition: bool,
    ) -> Option<Value> {
        let (a, b) = (self.prog.ir(x), self.prog.ir(y));
        if let Value::Bound(op, inner, source) = value {
            let (Ir::Bound { op: left, x }, Ir::Bound { op: right, x: next }) = (a, b) else {
                return None;
            };
            if left != op || right != op {
                return None;
            }
            let origin =
                self.remap_source((*x, from), (*next, to), |e| self.prog.pos(e) == *source)?;
            return Some(Value::Bound(*op, inner.clone(), self.prog.pos(origin)));
        }
        (same_definition
            && std::mem::discriminant(a) == std::mem::discriminant(b)
            && matches!(
                a,
                Ir::Null
                    | Ir::Bool(_)
                    | Ir::Num(_)
                    | Ir::Str(_)
                    | Ir::Bytes(_)
                    | Ir::Binary { .. }
                    | Ir::Interpolation { .. }
                    | Ir::Slice { .. }
                    | Ir::Call { .. }
                    | Ir::Unary {
                        op: crate::ir::UnOp::Neg | crate::ir::UnOp::Not,
                        ..
                    }
            )
            && self.closing_call(x).is_none())
        .then(|| value.clone())
    }

    // Pair source and destination terms in declaration order. Positions are
    // only compared within the old program. The new task supplies its own
    // position, definition and closure, even when earlier edits moved the field.
    fn prepare_constrained_task(&mut self, old: VertexId, field: VertexId) {
        let src = self.store.v(old);
        let dst = self.store.v(field);
        if src.conjuncts.len() != dst.conjuncts.len()
            || src.dynamic_binding
            || src.arc_type != crate::ir::ArcType::Member
            || src.extra.as_ref().is_some_and(|x| x.literal.is_some())
        {
            return;
        }
        let primitive = |v: &Value| {
            matches!(
                v,
                Value::Null | Value::Bool(_) | Value::Num(_) | Value::Str(_) | Value::Bytes(_)
            )
        };
        let (value, pos) = match &src.scalar {
            Some(v) if primitive(v) => (v, src.scalar_pos),
            None => {
                let Some((bound, pos)) = src
                    .constraints()
                    .iter()
                    .find(|(v, _)| matches!(v, Value::Bound(_, inner, ..) if primitive(inner)))
                else {
                    return;
                };
                (bound, *pos)
            }
            _ => return,
        };
        if pos.is_none() {
            return;
        }
        let mut target = None;
        let mut terms = Vec::new();
        for (from, to) in src.conjuncts.iter().zip(&dst.conjuncts) {
            let (ConjExpr::Expr(x), ConjExpr::Expr(y)) = (&from.expr, &to.expr) else {
                return;
            };
            if from.close.is_cyclic() || to.close.is_cyclic() {
                return;
            }
            terms.push((*x, *y));
            while let Some((x, y)) = terms.pop() {
                match (self.prog.ir(x), self.prog.ir(y)) {
                    (Ir::Unify(a, b), Ir::Unify(c, d)) => {
                        terms.push((*b, *d));
                        terms.push((*a, *c));
                    }
                    (Ir::Unify(..) | Ir::Disjunction { .. }, _)
                    | (_, Ir::Unify(..) | Ir::Disjunction { .. }) => return,
                    _ if self.prog.pos(x) == pos => {
                        let Some(saved) = self.saved_term(
                            value,
                            (x, from.env),
                            (y, to.env),
                            src.scalar_def == from.close.def.id,
                        ) else {
                            return;
                        };
                        if target.replace(((field, y, to.env), saved)).is_some() {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some((key, saved)) = target
            && let Some(t) = &mut self.tracking
            && let Some(Some(label)) = t.field(&self.store, field)
        {
            t.tasks.insert(key, (label, saved));
        }
    }

    pub(super) fn take_reused_task(&mut self, v: VertexId, e: ExprId, env: EnvId) -> Option<Value> {
        let t = self.tracking.as_mut()?;
        let (label, value) = t.tasks.remove(&(v, e, env))?;
        t.reads.reused_fields.insert(label);
        if let Value::Bound(_, inner, ..) = &value
            && let Err(err) = self.check_scalar_size(inner)
        {
            return Some(Value::Bottom(err));
        }
        Some(value)
    }

    /// A temporary expression belongs to its caller. A task forced by a
    /// lookup inside that expression must instead record its own inputs.
    pub(super) fn with_reader<R>(&mut self, v: VertexId, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(t) = &mut self.tracking else {
            return f(self);
        };
        let Some(reader) = t.field(&self.store, v) else {
            return f(self);
        };
        let outer = t.reader.replace(reader);
        let result = f(self);
        if let Some(t) = &mut self.tracking {
            t.reader = outer;
        }
        result
    }

    pub(super) fn record_reservation(&mut self, parent: VertexId, label: Label) {
        if let Some(t) = &mut self.tracking
            && parent == t.root
        {
            t.reads.reserved.insert(label);
        }
    }

    pub(super) fn record_read(&mut self, base: VertexId, label: Option<Label>) {
        let Some(t) = &mut self.tracking else { return };
        let Some(reader) = t.reader else { return };
        let Some(field) = t.field(&self.store, base) else {
            return;
        };
        let input = field.or(label);
        if input.is_some() && input == reader {
            return;
        }
        t.reads.readers.entry(input).or_default().insert(reader);
    }
}
