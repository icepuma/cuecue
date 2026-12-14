//! Resolving references, selectors and index expressions to vertices.

use super::expr::ReadMode;
use crate::engine::Engine;
use crate::error::{Bottom, ErrCode, EvalResult};
use crate::ir::{ArcType, ExprId, Ir, LetId, Pos};
use crate::kind::Kind;
use crate::label::{Feature, Label};
use crate::store::{Disjunct, EnvId, Status, VertexId};
use crate::value::Value;

impl Engine {
    /// Resolves a reference-like expression to the vertex it denotes. `Ok(None)` means the
    /// expression is not a reference and must be evaluated as a value.
    pub(crate) fn resolve(&mut self, e: ExprId, env: EnvId) -> EvalResult<Option<VertexId>> {
        self.resolve_ref(e, env, None)
    }

    /// Go's LetReference.resolve. A failed binding may still have usable
    /// fields. For example, `let X = a` inside `a` is cyclic but `X.b` need
    /// not be. Resolve through a separately cached, partially evaluated arc.
    fn let_reference(&mut self, env: EnvId, id: LetId) -> VertexId {
        let arc = self.let_vertex(env, id);
        let status = self.store.v(arc).status;
        // A let being finalized may have an active field that depends
        // on this reader. Resolve the reference in its own cached copy.
        let fault = self.fault(arc).map(|(_, b)| b.code);
        // getState schedules the raw arc. If it is still active, the
        // reference evaluates its expression in the binding environment.
        let raw = self.store.v(arc);
        let placeholder = raw.extra.as_ref().is_some_and(|x| x.scheduled.is_some())
            && raw.forward.is_none()
            && !raw.is_disjunction
            && raw.scalar.is_none()
            && !raw.is_list
            && !raw.is_struct;
        // A shared binding completes with its target. A running target
        // does not imply the binding itself is a cycle placeholder.
        let finished = self.store.v(self.store.deref(arc)).status == Status::Final;
        self.schedule_arc(arc);
        if fault.is_none() && (finished || placeholder || status == Status::Expanding) {
            return arc;
        }
        // Go keeps the arc for a provisional cycle. Our expanding vertex
        // itself represents that placeholder until a value is known.
        if status != Status::Final && fault == Some(ErrCode::Cycle) {
            return arc;
        }
        let cached = self.let_cache.get(&arc).copied();
        if let Some((v, recomputed)) = cached {
            // A cycle placeholder can be replaced once before finalization.
            // Recomputing a second time could recurse without limit.
            let x = self.store.v(self.store.deref(v));
            if recomputed
                || status == Status::Final
                || x.status == Status::Final
                || x.err.as_ref().is_none_or(|e| e.code != ErrCode::Cycle)
            {
                return v;
            }
        }
        let v = self.new_let_vertex(env, id);
        self.let_cache.insert(arc, (v, cached.is_some()));
        // A structural cycle in the declaration can still supply fields
        // through a dynamic binding. Let process_ref evaluate the cached
        // expression in its own scope, including the original cycle.
        if fault == Some(ErrCode::StructuralCycle) {
            self.store.vm(v).in_temp = true;
        }
        v
    }

    pub(super) fn resolve_ref(
        &mut self,
        e: ExprId,
        env: EnvId,
        mode: Option<ReadMode>,
    ) -> EvalResult<Option<VertexId>> {
        let pos = self.prog.pos(e);
        match self.prog.ir(e).clone() {
            Ir::FieldRef { up, label } => {
                let env = self.env_up(env, up);
                let p = self.store.env(env).vertex;
                // A lexical reference goes straight to Vertex.lookup.
                // A finalized scope has no active scheduler to propagate
                // errors from other declarations. Selectors instead
                // evaluate the whole operand through OpContext.node.
                let scope = self.store.deref(p);
                if self.store.v(scope).status == Status::Final
                    && let Some(a) = self.store.arc(scope, label)
                    && self.store.v(a).arc_type == ArcType::Member
                {
                    self.record_read(p, Some(label));
                    return Ok(Some(self.lookup_target(a, mode)));
                }
                self.lookup_ref(e, p, label, pos, mode, None).map(Some)
            }
            Ir::LetRef { up, id, .. } => {
                let env = self.env_up(env, up);
                // A let bound to a bare value reference (`let S = self`) denotes the
                // enclosing vertex itself, not a copy that would contain the let again (Go's
                // `ValueBinding`). Any other let is its own vertex.
                let x = self.prog.let_expr(id);
                if matches!(self.prog.ir(x), Ir::SelfRef | Ir::ValueRef { .. }) {
                    // This path bypasses the let vertex. A caller still
                    // depends on the binding as well as the selected field.
                    if self.tracking.is_some() {
                        let label = Label::ident(&mut self.int, self.prog.let_name(id), "");
                        self.record_read(self.store.env(env).vertex, Some(label));
                    }
                    return self.resolve_ref(x, env, mode);
                }
                // Go looks up the let arc in its enclosing vertex before it
                // reads the per-environment cache. Other keys can finish first.
                self.start_lookup_tasks(self.store.env(env).vertex, pos);
                let binding = self.let_reference(env, id);
                self.record_read(binding, None);
                Ok(Some(binding))
            }
            Ir::ValueRef { up, .. } => {
                let env = self.env_up(env, up);
                let x = *self.store.env(env);
                match x.label {
                    Some(l) => self.lookup(x.vertex, l, pos, mode).map(Some),
                    None => Ok(Some(x.vertex)),
                }
            }
            Ir::Import(p) => Ok(Some(self.pkg_root(p))),
            Ir::Vertex(v) => Ok(Some(v)),
            Ir::SelfRef => Ok(Some(self.store.env(env).vertex)),
            Ir::Selector { x, label } => {
                let w = self.resolve_vertex(x, env)?;
                self.operand_node(e, x, w, label.is_data())?;
                // Go reports selector errors at the selector (`b` of `x.b`).
                self.lookup_ref(e, w, label, self.prog.sel_pos(x), mode, Some(env))
                    .map(Some)
            }
            Ir::Index { x, index } => {
                let w = self.resolve_vertex(x, env)?;
                self.operand_node(e, x, w, true)?;
                let raw = match self.eval_scalar(index, env) {
                    Value::Bottom(b) => Value::Bottom(self.not_nil(b)),
                    v => v,
                };
                let label = self.index_label(index, &raw, env, pos)?;
                // Go reports at the index (`x.Src.Index.Pos()`).
                self.lookup_ref(e, w, label, self.prog.pos(index), mode, Some(env))
                    .map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Go's lookupRef. Only the marked lookup can discard its own trial.
    /// A failed operand, required field or impossible selection stays an error.
    fn lookup_ref(
        &mut self,
        expr: ExprId,
        base: VertexId,
        label: Label,
        pos: Pos,
        mode: Option<ReadMode>,
        env: Option<EnvId>,
    ) -> EvalResult<VertexId> {
        // A direct bottom check finalizes the arc. A nested operand
        // yields instead, so the guard supplying it can detect the
        // pending parent task when unblockTasks freezes its input.
        let prior = self.yielding_guard;
        let yields = matches!(mode, Some(ReadMode::Concrete) | None)
            || matches!(mode, Some(ReadMode::Resolver(v)) if self.store.v(v).in_temp);
        if yields
            && let Some((owner, _, body)) = self.running_comp
            && env.is_some_and(|e| self.store.env(e).vertex == owner)
            && self.selector_pending(self.store.deref(base))
        {
            self.yielding_guard = Some((owner, body));
        }
        let result = self.lookup(base, label, pos, mode);
        self.yielding_guard = prior;
        if self.trials.is_empty() || !result.as_ref().is_err_and(|e| e.is_incomplete()) {
            return result;
        }
        let Some(&owner) = self.prog.optional_refs.get(&expr) else {
            return result;
        };
        let Some(i) = self.trials.iter().rposition(|t| t.owner == owner) else {
            return result;
        };
        let base = self.store.deref(base);
        if self
            .store
            .arc(base, label)
            .is_some_and(|a| self.store.v(a).arc_type == ArcType::Required)
        {
            return result;
        }
        if let Some(found) = self.lookup_in_try_target(base, label, pos) {
            return Ok(found);
        }
        self.trials[i].skip = true;
        result
    }

    /// The struct body may shadow fields already present in the enclosing
    /// value. Follow the same relative path through each enclosing target.
    fn lookup_in_try_target(
        &mut self,
        mut base: VertexId,
        label: Label,
        pos: Pos,
    ) -> Option<VertexId> {
        for i in (0..self.trials.len()).rev() {
            let trial = &self.trials[i];
            let Some(path) = self.rel_path(trial.root, base) else {
                continue;
            };
            base = trial.target?;
            for key in path {
                base = self.lookup(base, key, pos, None).ok()?;
            }
            if let Ok(arc) = self.lookup(base, label, pos, None) {
                return Some(arc);
            }
        }
        None
    }

    /// Go's `LabelFromValue`: the label an index value selects. `pos` is the index
    /// expression's.
    pub(crate) fn index_label(
        &mut self,
        src: ExprId,
        raw: &Value,
        env: EnvId,
        pos: Pos,
    ) -> EvalResult<Label> {
        let v = self.concrete(raw);
        let k = self.kind_of(&v);
        // Go's Pos(v): where the value is declared (a reference's target).
        let vpos = |this: &mut Engine| {
            let w = match raw {
                Value::Vertex(w) => Some(*w),
                _ => this.resolve(src, env).ok().flatten(),
            };
            match w {
                Some(w) => {
                    let w = this.store.deref(w);
                    (this.store.v(w).pos.first().copied())
                        .or_else(|| this.conjunct_positions(w).first().copied())
                        .unwrap_or(pos)
                }
                None => this.prog.pos(src),
            }
        };
        let ground = |this: &mut Engine, want: &str| {
            let s = this.fmt_value(&v);
            let p = vpos(this);
            // Go's `addErrf(IncompleteError, Pos(v), msgGround, …)`.
            Err(Bottom::incomplete(format!(
                "invalid non-ground value {s} (must be concrete {want})"
            ))
            .at(p)
            .primary()
            .arc())
        };
        match &v {
            Value::Bottom(b) => Err(b.clone()),
            Value::Num(n) if n.is_int() => match crate::num::to_i64(n) {
                Some(i) if i >= 0 => Ok(Label::index(u32::try_from(i).unwrap_or(u32::MAX))),
                _ if matches!(self.prog.ir(src), Ir::Num(_) | Ir::Unary { .. }) => {
                    // A constant is always an error.
                    Err(Bottom::eval(format!(
                        "invalid index {} (index must be non-negative)",
                        n.to_cue()
                    ))
                    .at(pos)
                    .primary()
                    .at(self.prog.pos(src))
                    .arc())
                }
                _ => {
                    let vp = vpos(self);
                    Err(Bottom::eval(format!(
                        "index {} out of range [{}]",
                        self.fmt_expr(src),
                        n.to_cue()
                    ))
                    .at(pos)
                    .primary()
                    .at(self.prog.pos(src))
                    .at(vp)
                    .arc())
                }
            },
            Value::Str(s) => Ok(Label::string(&mut self.int, s)),
            _ if k == Kind::INT || k == Kind::NUMBER => ground(self, "int"),
            _ if k == Kind::STRING => ground(self, "string"),
            _ => Err(Bottom::eval(format!(
                "invalid index {} (invalid type {})",
                self.fmt_expr(src),
                k.name()
            ))
            .at(pos)
            .primary()
            .at(self.prog.pos(src))
            .arc()),
        }
    }

    /// Go's `OpContext.node`: the operand `x` of selector or index `orig` must be a struct or
    /// list. A value that may still become one is incomplete; a disjunction is left to the
    /// lookup, which selects its default. Only a `scalar` access (a regular selector or an
    /// index) unwraps the operand to a scalar and rejects it.
    fn operand_node(
        &mut self,
        orig: ExprId,
        x: ExprId,
        w: VertexId,
        scalar: bool,
    ) -> EvalResult<()> {
        use crate::kind::Kind;
        if self.selector_pending(self.store.deref(w)) {
            return Ok(());
        }
        self.expand(w);
        let wd = self.store.deref(w);
        let kind = self.kind_of(&Value::Vertex(wd));
        let wx = self.store.v(wd);
        // A shared reference follows its target. An unshared arc can still
        // expose the base selected when its parent requested the field set.
        let k = if wx.status < Status::Finalizing
            && !wx.is_struct
            && !wx.is_list
            && wx.scalar.is_none()
        {
            wx.extra.as_ref().and_then(|e| e.arc_base).unwrap_or(kind)
        } else {
            kind
        };
        // Go's node checks the base value before CompleteArcsShallow.
        // Only descendants of dynamic roots are non-rooted (fields.go).
        if wx.in_temp
            && wx.status == Status::Finalizing
            && (wx.is_struct || wx.is_list)
            && wx.extra.as_ref().is_none_or(|e| e.temp_of.is_none())
        {
            if let Some(err) = wx.err.as_ref().filter(|e| !e.is_incomplete()) {
                return Err(err.clone());
            }
            let x = self.store.vm(wd);
            if let Some(err) = x.extra.as_mut().and_then(|e| e.pending_error.take()) {
                x.err = Some(err);
                return Ok(());
            }
        }
        let wx = self.store.v(wd);
        // A failed read of the active choice is the operand error. A
        // missing-field diagnostic would hide the cycle from the choice.
        if let Some(err) = &wx.err
            && let Some(owner) = err.deferred.as_ref().and_then(|d| d.disjunction)
            && self.disjunct_of.contains_key(&owner)
        {
            return Err(err.clone());
        }
        if wx.status == Status::Final
            && let Some((_, err)) = self.fault(wd)
        {
            if !err.is_incomplete() {
                // OpContext.node adds the same bottom that unifyNode recorded.
                return Err(err.combined_with_self());
            }
            if err.deferred.as_ref().is_some_and(|d| d.concrete_cycle) {
                return Err(err);
            }
        }
        if let Some(err) = &wx.err {
            if wx.extra.as_ref().is_some_and(|e| e.field_set_failed) {
                return Err(err.clone());
            }
            return Ok(());
        }
        // Go's node selects the default before checking its kind. Only a
        // regular selector or an index unwraps the selected scalar.
        let k = if wx.is_disjunction {
            let Some(selected) = Disjunct::unique_default(wx.disjuncts()).cloned() else {
                return Err(self
                    .unresolved_disjunction(&Value::Vertex(wd), self.prog.pos(orig))
                    .arc());
            };
            self.kind_of(&selected)
        } else if wx.status == Status::Expanding && wx.scalar.is_none() {
            // A pending reference may still acquire its value. An ambiguous
            // choice above already has its own error at the whole selector.
            return Ok(());
        } else {
            k
        };
        if k.is_bottom() {
            return Ok(());
        }
        if scalar && !k.overlaps(Kind::STRUCT.join(Kind::LIST)) {
            return Err(self.invalid_selector_operand(x, k).arc());
        }
        if k.overlaps(Kind::STRUCT) && k != Kind::STRUCT && k != Kind::LIST {
            return Err(Bottom::incomplete(format!(
                "{} undefined as {} is incomplete (type {})",
                self.fmt_expr(orig),
                self.fmt_expr(x),
                k.name()
            ))
            .at(self.prog.pos(x))
            // Go's `addErrf(IncompleteError, Pos(x), …)`.
            .primary()
            .at(self.prog.pos(orig))
            .arc());
        }
        Ok(())
    }

    fn invalid_selector_operand(&mut self, x: ExprId, kind: Kind) -> Bottom {
        let source = if let Some(text) = self.prog.selector_sources.get(&x) {
            text.to_string()
        } else if let Some(text) = self.prog.lit_text(x) {
            text.to_owned()
        } else if let Some(name) = self.prog.ranges.get(&x)
            && let Some(text) = crate::compile::builtin_range_source(name, " & ")
        {
            text
        } else {
            self.fmt_expr(x)
        };
        Bottom::eval(format!(
            "invalid operand {source} (found {}, want list or struct)",
            kind.name()
        ))
        .at(self.prog.pos(x))
        .primary()
    }

    /// Go's doDisjunct forwards the original vertex to the current overlay
    /// for field reads, including those from siblings. A disjunct itself
    /// has no such forwarding. Only its own descendants see its overlay.
    /// The reference itself and scalar waits stay on the original arc.
    pub(super) fn field_source(&self, mut w: VertexId, env: EnvId) -> VertexId {
        let site = self
            .parked
            .last()
            .map_or(self.store.env(env).vertex, |c| c.v);
        while let Some(&(active, _)) = self.disjunct_of.get(&w).and_then(|ds| ds.last())
            && (!self.store.v(w).is_disjunct || self.is_ancestor(active, site))
        {
            w = active;
        }
        w
    }

    /// Resolves or evaluates `x` to a vertex (for selectors and indexing).
    pub(crate) fn resolve_vertex(&mut self, x: ExprId, env: EnvId) -> EvalResult<VertexId> {
        let r = self.resolve(x, env).map_err(|b| self.not_nil(b));
        if let Some(w) = r? {
            let w = self.field_source(w, env);
            // A literal struct already has a shape. Only the selected
            // child needs its producers. A resolver or disjunction must
            // first receive the declarations that determine its value.
            if self.running_comp.is_some() {
                self.schedule_arc(w);
            }
            if self.running_comp.is_none() || !self.store.v(w).is_struct {
                self.run_parent_tasks(w, false);
            }
            // unifyNode keeps the operand source while it evaluates the reference.
            let outer = self
                .operand_source
                .replace((self.store.deref(w), self.prog.pos(x)));
            self.process_ref(w, Some(ReadMode::Selector));
            // If an outer operand is already evaluating this node, its
            // lookup owns the disjunction and any missing-field error.
            let owner = self.store.deref(w);
            if outer.is_none_or(|(target, _)| target != owner) {
                // processRef requests fieldSetKnown. A selector that returns
                // to a suspended resolver must first settle its alternatives,
                // even if the field is present in the original arc list.
                let suspended = self.store.v(owner).status == Status::Expanding
                    && self.parked.last().is_some_and(|c| c.v != owner)
                    && self
                        .parked
                        .iter()
                        .rev()
                        .find(|c| c.v == owner)
                        .is_some_and(|c| c.resolver.is_some() && !c.disjunctions.is_empty());
                if suspended {
                    self.run_unstarted(owner, self.prog.pos(x));
                }
                if suspended || self.running_comp.is_some_and(|(v, ..)| v == owner) {
                    self.run_active_disjunction(owner);
                }
            }
            self.operand_source = outer;
            return Ok(w);
        }
        let mut source = None;
        let value = self.eval_with_source(x, env, ReadMode::Value, &mut source);
        if let Value::Bottom(b) = value {
            if source.is_some() && !b.is_incomplete() {
                return Err(b.combined_with_self());
            }
            return Err(b);
        }
        // A predeclared range is a constraint value in Go, even though its
        // synthetic conjunction is evaluated in a temporary vertex here.
        if self.prog.ranges.contains_key(&x) {
            let kind = self.kind_of(&value);
            return Err(self.invalid_selector_operand(x, kind).arc());
        }
        // OpContext.node keeps an inline vertex for hidden fields and
        // definitions. Only a regular lookup unwraps its scalar.
        if let Some(w) = source
            && self
                .store
                .v(w)
                .extra
                .as_ref()
                .is_some_and(|n| n.temp_of == Some(x))
        {
            return Ok(w);
        }
        match value {
            Value::Vertex(w) => Ok(w),
            other => {
                let kind = self.kind_of(&other);
                if kind.overlaps(Kind::STRUCT) {
                    // OpContext.node leaves a possible struct incomplete. Pass
                    // it to operand_node for the full selector or index error.
                    Ok(self.value_vertex(other))
                } else {
                    Err(self.invalid_selector_operand(x, kind).arc())
                }
            }
        }
    }

    /// Go's `processRef`: an operand reference not reached through a cycle counts as new
    /// structure on the vertex it reads (see "Lookups in inline cycles" in Go's cycle.go),
    /// and on the vertex that one comes to share once evaluated.
    /// Go calls it from `unifyNode`, for the operands of selectors and indices and the
    /// sources of `for` clauses.
    pub(super) fn process_ref(&mut self, w: VertexId, mode: Option<ReadMode>) {
        let mut v = self.store.deref(w);
        loop {
            let status = self.store.v(v).status;
            if self.cycle_refs.is_none() && status < Status::Expanded {
                self.store.vm(v).extra().looked_up = true;
            }
            if status == Status::Unprocessed || self.store.v(v).has_deferred_tasks() {
                self.expand_to(v, mode);
            }
            let w = self.store.deref(v);
            if w == v {
                return;
            }
            v = w;
        }
    }

    /// Look up arc `label` of `p`, expanding `p` as needed.
    pub(crate) fn lookup(
        &mut self,
        p: VertexId,
        label: Label,
        pos: Pos,
        mode: Option<ReadMode>,
    ) -> EvalResult<VertexId> {
        self.lookup_arc(p, label, pos, mode)
            .map(|a| self.lookup_target(a, mode))
    }

    // A resolver task checks the declared field's openness before it
    // follows the reference. Other reads can use the shared value.
    fn lookup_target(&self, a: VertexId, mode: Option<ReadMode>) -> VertexId {
        if matches!(mode, Some(ReadMode::Resolver(_))) || self.shares_opened(a) {
            a
        } else {
            self.store.deref(a)
        }
    }

    fn selector_pending(&self, v: VertexId) -> bool {
        self.store
            .v(v)
            .extra
            .as_ref()
            .and_then(|e| e.deferred_tasks.as_ref())
            .is_some_and(|ctx| ctx.can_defer_comps(Some(ReadMode::Selector)))
    }

    /// Go's Vertex.lookup starts the remaining tasks of the lookup scope.
    fn start_lookup_tasks(&mut self, p: VertexId, pos: Pos) -> VertexId {
        let p = self.store.deref(p);
        if self.store.v(p).status == Status::Expanding {
            let source = self
                .parked
                .last()
                .and_then(|ctx| ctx.resolver)
                .map_or(pos, |(e, _)| self.prog.pos(e));
            self.run_unstarted(p, source);
            return self.store.deref(p);
        }
        p
    }

    /// Return the declared arc, preserving its source for Value.LookupPath.
    pub(crate) fn lookup_arc(
        &mut self,
        p: VertexId,
        label: Label,
        pos: Pos,
        mode: Option<ReadMode>,
    ) -> EvalResult<VertexId> {
        let target = match mode {
            Some(ReadMode::Resolver(v)) => Some(v),
            _ => None,
        };
        // A missing label can become available after an edit.
        self.record_read(p, Some(label));
        // Vertex.lookup observes existing failures before running the
        // parent tasks of the requested arc. A reserved sibling cannot
        // change this arc, so its producer can wait for a later read.
        let owner = self.store.deref(p);
        let deferred = self.selector_pending(owner);
        let prior = deferred.then(|| self.foreign_lookup_error(owner)).flatten();
        self.expand_to(p, deferred.then_some(ReadMode::Lookup(label)));
        let mut p = self.start_lookup_tasks(p, pos);
        // Vertex.lookup runs the parent tasks of a reserved arc even
        // when the selector belongs to a guard on a different struct.
        if self.store.v(p).status == Status::Expanding
            && self.running_comp.is_some_and(|(owner, ..)| owner != p)
            && let Some(a) = self.store.arc(p, label)
            && self.store.v(a).arc_type == ArcType::NotPresent
            && self.has_ready_producer(p, label)
        {
            self.run_arc_producers(p, a, false);
        }
        // Selecting into a disjunction uses its default, a vertex without conjuncts of its
        // own in Go.
        let disjunct = self.store.v(p).is_disjunction;
        if disjunct {
            // A failed disjunction has a bottom value. Propagate its error
            // before attempting to select a default from the alternatives.
            if let Some(b) = &self.store.v(p).err {
                return Err(b.clone());
            }
            if let Some(d) = self.default_vertex(p) {
                self.expand(d);
                p = self.store.deref(d);
            } else {
                return Err(self.unresolved_disjunction(&Value::Vertex(p), pos).arc());
            }
        }
        if let Some((owner, _, body)) = self.running_comp {
            match self.store.arc(p, label) {
                Some(a) if self.store.v(a).arc_type == ArcType::Member => {
                    if target.is_some() {
                        self.run_parent_tasks(a, false);
                    }
                }
                _ if self.unblocking.is_none()
                    && self.pending_producer(owner, p, label, Some(body)) =>
                {
                    // The guard owns this wait. It retries in the same
                    // scheduler, without invalidating the enclosing vertex.
                    self.waits += 1;
                    return Err(Bottom::new(ErrCode::Cycle, self.missing_field(p, label))
                        .at(pos)
                        .primary()
                        .arc());
                }
                _ => {}
            }
        }
        let mut foreign = self.foreign_lookup_error(p);
        // Vertex.lookup unifies an unprocessed nonmember before reporting
        // its absence. The arc's getErr consumes the pending context error
        // once. Later reads find a completed arc and retain the error.
        if (foreign.is_some() || prior.is_some())
            && !self.attempt_only
            && matches!(
                mode,
                Some(ReadMode::Resolver(_) | ReadMode::FieldSet | ReadMode::ClosedArgument)
            )
            && let Some(a) = self.store.arc(p, label)
            && self.store.v(a).arc_type != ArcType::Member
            && self.store.v(a).status == Status::Unprocessed
        {
            self.expand_to(a, Some(ReadMode::FieldSet));
            foreign = None;
        } else if deferred {
            foreign = prior;
        }
        let px = self.store.v(p);
        // Selecting into an erroneous value fails with its error; a value still incomplete
        // because of a reference cycle may yet resolve. A let is evaluated per reference
        // (Go's `LetReference` cache vertex) only as far as a lookup needs (`processRef`):
        // its errors stay with its tasks (`nodeContext.errs`) until it is finalized or has
        // disjunctions, so a lookup reads its fields so far.
        // A pending task's incomplete error is not yet the vertex
        // value. Vertex.lookup still propagates a lookup failure from
        // another root, including the root of an inline expression.
        let task_errs_pending = !px.is_disjunction
            && ((self.let_vertices.contains(&p) && px.status != Status::Final)
                || (px.status < Status::Finalizing
                    && px.err.as_ref().is_some_and(|e| {
                        e.code == ErrCode::Incomplete || px.in_temp && e.is_incomplete()
                    })));
        // The error of comprehensions blocked when it was expanded becomes the value only
        // when it is finalized (Go's `nodeContext.errs`).
        let blocked = px.status != Status::Final
            && px
                .extra
                .as_ref()
                .and_then(|x| x.blocked_err.as_ref())
                .zip(px.err.as_ref())
                .is_some_and(|(task, err)| std::sync::Arc::ptr_eq(task, err));
        // A producer can be waiting on a sibling whose task is still
        // ready. Such a guard has no blocked target yet, but its own
        // pending arc is still part of the wait.
        let unrelated = blocked
            && !self.pending_producer(p, p, label, None)
            && px.comps().is_some_and(|x| {
                !x.blocked.is_empty() && x.blocked.iter().all(|(_, _, ls)| !ls.contains(&label))
            });
        let scheduled = self.store.arc(p, label);
        let arc = scheduled.filter(|&a| self.store.v(a).arc_type != ArcType::NotPresent);
        // During completeAllArcs a struct can still read its declared fields.
        if let Some(e) = &px.err
            && !(px.status == Status::Finalizing && px.is_struct && arc.is_some())
            && !task_errs_pending
            && !blocked
            && (!e.is_incomplete() || (e.code != ErrCode::Cycle && px.status != Status::Expanding))
        {
            return Err(e.clone());
        }
        // Go's `unblockTasks`: an arc no waiting task declares is absent.
        // A pattern filter can read its owner after its field set is
        // fixed. A missing field then has no producer left to wait for.
        let expanding = px.status == Status::Expanding
            && (!px.fields_known
                || (mode == Some(ReadMode::BottomCheck)
                    && px.checks().is_some_and(|c| !c.patterns.is_empty())))
            && !deferred
            && !self.absent_now(p, label)
            && !self.guards_exclude(p, label);
        let scalar = px.scalar.clone();
        match arc {
            Some(a) => {
                let at = self.store.v(a).arc_type;
                match at {
                    ArcType::Member => {
                        if let Some(error) = foreign {
                            let Some(v) = target else {
                                return Err(error);
                            };
                            // processResolver schedules the member even if
                            // the lookup also set an OpContext error.
                            self.resolver_error = Some((v, error));
                        }
                        Ok(a)
                    }
                    _ => {
                        let n = label.selector(&self.int);
                        let msg = if at == ArcType::Required {
                            format!("required field missing: {n}")
                        } else {
                            format!("cannot reference optional field: {n}")
                        };
                        // Go's `NewPosf(pos, …)`.
                        let mut error = Bottom::incomplete(msg).at(pos).primary().arc();
                        if let Some(other) = foreign {
                            error = crate::error::combine(error, other);
                        }
                        // Vertex.lookup returns arcReturn after AddBottom for ArcRequired.
                        // A pending let can still expose the arc's fields to a selector.
                        if at == ArcType::Required
                            && let Some(v) = target
                        {
                            self.add_err(v, error);
                            Ok(a)
                        } else {
                            Err(error)
                        }
                    }
                }
            }
            // Go's `attemptOnly` lookup of an arc the vertex may still declare: a pending
            // arc, which is no value yet, without an error.
            // Go's `Vertex.lookup`: a closed vertex that does not accept the field can never
            // get it, so no pending arc is created (`!v.Accept(f)`): reported as missing below.
            None if expanding
                && self.attempt_only
                && self.task_running(p)
                && !self.rejects(p, label) =>
            {
                let b = self.not_yet(p, label, pos);
                // Only an unscheduled lookup yields nil. A parent task
                // can still supply a reserved field, so its reader retries.
                if scheduled.is_none() {
                    self.nil_lookup = Some(b.clone());
                }
                Err(b)
            }
            // Vertex.lookup in yield mode waits for arcTypeKnown. When
            // unblockTasks freezes the arc, an expression reads an absent
            // field. A guard finalizing it directly still sees ArcPending.
            None if self.declared_now(p, label)
                || (matches!(mode, Some(ReadMode::BottomCheck | ReadMode::FieldSet))
                    && self.blocked_arc(p, label)) =>
            {
                let n = label.selector(&self.int);
                Err(
                    Bottom::new(ErrCode::Cycle, format!("cyclic reference to field {n}"))
                        .at(pos)
                        .primary()
                        .arc(),
                )
            }
            None if expanding && !self.rejects(p, label) => {
                // A waiting expression reserves its pending arc. Vertex.Elems
                // includes that arc when reporting an index error on retry.
                let reader = self.parked.last().map(|c| c.v);
                if target.is_none() && reader == Some(p) {
                    self.field_arc(p, label);
                }
                // Go propagates the disjunct's finalization to its fields.
                // A pending field cannot satisfy an alternative's lookup.
                if self.waits_on_frozen_resolver(p)
                    || reader.is_some_and(|r| self.in_disjunct(r))
                    || (label.as_index().is_some()
                        && !self.kind_of(&Value::Vertex(p)).overlaps(Kind::LIST))
                {
                    return self.missing_arc(p, label, pos, disjunct, unrelated, foreign);
                }
                Err(self.not_yet(p, label, pos))
            }
            None => {
                if label.is_data()
                    && let Some(s) = scalar
                {
                    let s = self.fmt_value(&s);
                    return Err(Bottom::eval(format!(
                        "invalid selector {}: {s} is not a struct or list",
                        label.selector(&self.int)
                    ))
                    .at(pos)
                    .arc());
                }
                self.missing_arc(p, label, pos, disjunct, unrelated, foreign)
            }
        }
    }

    fn lookup_root(&self, mut v: VertexId) -> VertexId {
        // Go's newInlineVertex has no parent. Here the link remains for
        // cycle detection and is not part of the diagnostic's path.
        while let Some(parent) = self.store.v(v).parent {
            let node = self.store.v(v);
            if node.extra.as_ref().is_some_and(|x| x.temp_of.is_some()) {
                break;
            }
            v = parent;
        }
        v
    }

    fn foreign_lookup_error(&mut self, v: VertexId) -> Option<std::sync::Arc<Bottom>> {
        let x = self.store.v(v);
        let error = x.err.as_ref().or_else(|| {
            // Before finalization the guard error belongs to the task.
            // Combining several failures leaves no single lookup root.
            let ctx = x.extra.as_ref()?.deferred_tasks.as_ref()?;
            let [(_, err, _)] = ctx.pending.as_slice() else {
                return None;
            };
            Some(err)
        })?;
        if x.status >= Status::Finalizing || error.code != ErrCode::Incomplete {
            return None;
        }
        let source = error.deferred.as_ref()?.lookup_node?;
        if self.lookup_root(source) == self.lookup_root(v) {
            return None;
        }
        Some(self.at_node(v, error.clone()))
    }

    fn missing_arc(
        &mut self,
        p: VertexId,
        label: Label,
        pos: Pos,
        disjunct: bool,
        unrelated: bool,
        foreign: Option<std::sync::Arc<Bottom>>,
    ) -> EvalResult<VertexId> {
        // Go's reportFieldIndexError: an index into a value that can never be a list.
        let x = self.store.v(p);
        let partial = x.status < Status::Finalizing
            && x.err
                .as_ref()
                .is_some_and(|b| b.code == ErrCode::Incomplete);
        let kind = x.kind;
        if let Some(i) = label.as_index() {
            let k = if partial {
                kind
            } else {
                self.kind_of(&Value::Vertex(p))
            };
            if !k.is_bottom() && !k.overlaps(Kind::LIST) {
                return Err(Bottom::eval(format!(
                    "invalid index {i} (found {}, want list)",
                    k.name()
                ))
                .at(pos)
                .primary()
                .arc());
            }
        }
        // Go's addVertexPositions: where the selected value was declared, by field
        // or by expression.
        let decls = if disjunct {
            Vec::new()
        } else {
            self.decl_positions(p)
        };
        // Go's reportFieldError: the code of the value's own error, else incomplete
        // as the field may still be added, unless the value can never accept it.
        // An error from a suspended comprehension belongs to the task.
        // It cannot determine the error code of an unrelated lookup.
        let code = if partial && label.is_regular() && !kind.overlaps(Kind::STRUCT) {
            ErrCode::Eval
        } else if !unrelated && let Some(e) = &self.store.v(p).err {
            if self.resolver_finished(e) {
                ErrCode::Incomplete
            } else {
                e.code
            }
        } else if self.accepts(p, label) {
            ErrCode::Incomplete
        } else {
            ErrCode::Eval
        };
        let mut err = Bottom::new(code, self.missing_field(p, label));
        if label.is_regular()
            && let Some(candidate) = self.field_suggestion(p, label)
        {
            err.deferred().suggestion = Some(candidate.selector(&self.int));
        }
        if matches!(code, ErrCode::Incomplete | ErrCode::Cycle) {
            err.deferred().lookup_node = Some(p);
        }
        let mut err = err.at(pos).at_all(&decls).primary().arc();
        // A scalar expression that cannot supply its concrete operand
        // has an evaluation error of its own. Preserve it alongside the
        // failed lookup, even if the expression is a hidden definition.
        if code == ErrCode::Cycle
            && let Some(b) = &self.store.v(p).err
            && b.deferred.as_ref().is_some_and(|d| d.concrete_cycle)
        {
            err = crate::error::combine(err, b.clone());
        }
        if let Some(other) = foreign {
            return Err(crate::error::combine(err, other));
        }
        Err(err)
    }

    /// Only suggest a public field that can be selected and has no competing match.
    fn field_suggestion(&self, p: VertexId, label: Label) -> Option<Label> {
        let name = self.int.str(label.sym());
        let mut found = None;
        for &id in &self.store.v(p).arcs {
            let arc = self.store.v(id);
            if arc.arc_type == ArcType::Member
                && arc.label.is_regular()
                && one_edit_apart(name, self.int.str(arc.label.sym()))
            {
                if found.is_some_and(|prev| prev != arc.label) {
                    return None;
                }
                found = Some(arc.label);
            }
        }
        found
    }

    pub(super) fn waits_for_field(&self, v: VertexId, parent: VertexId) -> bool {
        self.cycle_waits.get(&v).is_some_and(|wait| {
            wait.reads
                .iter()
                .any(|&(p, label)| p == parent && label.is_some())
        })
    }

    /// After unblockTasks freezes a scalar read, a second resolver
    /// waiting on that same expression must finish its field lookup
    /// before the expression can resume. Its absent field is incomplete,
    /// not another scalar cycle.
    fn waits_on_frozen_resolver(&self, p: VertexId) -> bool {
        self.parked
            .iter()
            .rev()
            .find(|c| c.v == p)
            .is_some_and(|c| {
                c.operand_waits.iter().any(|&(w, _, mode)| {
                    mode == ReadMode::Concrete
                        && self
                            .store
                            .v(w)
                            .extra
                            .as_ref()
                            .is_some_and(|x| x.frozen_cycle.is_some())
                        && (self.resolver_running(w) || self.waits_for_field(w, p))
                })
            })
    }

    /// Whether `label` of `p` is declared by a comprehension of `p` blocked on a vertex still
    /// being evaluated (Go's pending arc whose parent task waits): `cyclic reference`.
    fn blocked_arc(&self, p: VertexId, label: Label) -> bool {
        self.store.v(p).comps().is_some_and(|e| {
            e.blocked.iter().any(|(_, on, ls)| {
                self.store.v(*on).status == Status::Expanding && ls.contains(&label)
            })
        })
    }

    /// Whether `label` may be a field of `p` (Go's `Vertex.Accept`): definitions and hidden
    /// fields always, an element of a list below its length or if the list is open, a field
    /// of a struct that is open, has it, or whose closedness allows it; a disjunction if any
    /// of its disjuncts does.
    pub(crate) fn accepts(&mut self, p: VertexId, label: Label) -> bool {
        if label.is_def() || label.is_hidden() {
            return true;
        }
        let feature = label
            .as_index()
            .map_or(Feature::Field(label), Feature::Index);
        self.accepts_feature(p, feature)
    }

    pub(crate) fn accepts_feature(&mut self, p: VertexId, feature: Feature) -> bool {
        let p = self.store.deref(p);
        if self.store.v(p).is_disjunction {
            let ds = self.store.v(p).disjuncts().to_vec();
            return ds.iter().any(|d| match d.value {
                Value::Vertex(w) => self.accepts_feature(w, feature),
                _ => false,
            });
        }
        let x = self.store.v(p);
        let label = match feature {
            Feature::Field(label) => Some(label),
            Feature::AnyString => None,
            Feature::Index(_) | Feature::AnyIndex if !x.is_list => {
                return self.kind_of(&Value::Vertex(p)).overlaps(Kind::LIST);
            }
            Feature::AnyIndex => return !Self::fixed_length_list(x),
            Feature::Index(i) => {
                return !Self::fixed_length_list(x)
                    || (i as usize)
                        < x.arcs
                            .iter()
                            .filter(|&&a| self.store.v(a).label.as_index().is_some())
                            .count();
            }
        };
        let k = if self.selector_pending(p) {
            x.kind
        } else {
            self.kind_of(&Value::Vertex(p))
        };
        // A conflict can erase the struct kind. Go's Vertex.Accept
        // still checks its declarations, but rejects scalar bottoms.
        let struct_error = k.is_bottom()
            && self
                .store
                .v(p)
                .extra
                .as_ref()
                .is_some_and(|e| !e.structs.is_empty());
        if !k.overlaps(Kind::STRUCT) && !struct_error {
            return false;
        }
        // Go's Vertex.Accept tests whether a lookup might succeed. Any
        // matching pattern suffices here. checkTypos verifies all groups.
        if self.is_open_struct(p) {
            return true;
        }
        label.is_some_and(|l| self.store.arc(p, l).is_some())
            || (0..self.store.v(p).patterns().len())
                .any(|i| self.pattern_matches(p, i, label.unwrap_or(Label::ANY_STRING)))
    }

    /// Go's reportFieldIndexError selects the message from the label,
    /// even while the target vertex has no known kind.
    fn missing_field(&self, p: VertexId, label: Label) -> String {
        match label.as_index() {
            // Go counts the elements (`Vertex.Elems`), not definitions beside them.
            Some(i) => {
                let n = (self.store.v(p).arcs.iter())
                    .filter(|&&a| self.store.v(a).label.as_index().is_some())
                    .count();
                format!("index out of range [{i}] with length {n}")
            }
            None => format!("undefined field: {}", label.selector(&self.int)),
        }
    }

    /// A field of a vertex still being evaluated: a reference cycle, which a concrete value
    /// from another conjunct or a later retry may resolve.
    /// (Go's `ArcPending` arc, reported by `reportFieldIndexError` with the cycle's code.)
    fn not_yet(&mut self, p: VertexId, label: Label, pos: Pos) -> std::sync::Arc<Bottom> {
        self.blocked_reads.push((p, Some(label)));
        self.waits += 1;
        // A ready producer can still answer the lookup. Only a field
        // waiting on a running task forms a blocked dependency.
        if !self.has_ready_producer(p, label) {
            self.wait_target = Some(p);
        }
        let mut b = Bottom::new(ErrCode::Cycle, self.missing_field(p, label))
            .at(pos)
            .at_all(&self.decl_positions(p))
            .primary();
        // A resolver copied from another vertex can be reading the
        // same pending arc as the original resolver.
        if let Some((expr, refs)) = self.parked.last().and_then(|c| c.resolver)
            && refs.0 != 0
        {
            let source = self.refs[refs.0 as usize].arc;
            if self
                .parked
                .iter()
                .any(|c| c.v == source && c.resolver.is_some_and(|(e, _)| e == expr))
            {
                b.deferred().value_wait = Some(source);
            }
        }
        b.arc()
    }

    pub(super) fn resolver_running(&self, v: VertexId) -> bool {
        self.parked.iter().any(|c| c.v == v && c.resolver.is_some())
    }

    pub(super) fn resolver_finished(&self, err: &Bottom) -> bool {
        err.deferred
            .as_ref()
            .and_then(|d| d.value_wait)
            .is_some_and(|v| self.store.v(v).status == Status::Final)
    }

    /// The arc a field reference or selector `e` names, before following structure sharing
    /// (Go's `LookupRaw`).
    pub(crate) fn raw_arc(&mut self, e: ExprId, env: EnvId) -> Option<VertexId> {
        let (p, label) = match self.prog.ir(e).clone() {
            Ir::FieldRef { up, label } => {
                let env = self.env_up(env, up);
                (self.store.env(env).vertex, label)
            }
            Ir::Selector { x, label } => (self.resolve(x, env).ok()??, label),
            _ => return None,
        };
        self.store.arc(self.store.deref(p), label)
    }

    /// Whether `p` is closed and does not accept `label` (Go's `!v.IsOpenStruct() &&
    /// !v.Accept(f)`).
    fn rejects(&mut self, p: VertexId, label: Label) -> bool {
        !self.is_open_struct(p) && !self.accepts(p, label)
    }

    pub(crate) fn explicitly_open(&self, w: VertexId) -> bool {
        let Some(x) = self.store.v(w).extra.as_ref() else {
            return false;
        };
        x.structs.iter().any(|s| {
            self.prog
                .strukt(s.sid)
                .decls
                .iter()
                .any(|d| matches!(d, crate::ir::Decl::Ellipsis))
        })
    }

    /// Go's `Vertex.IsOpenStruct`: open with an ellipsis, closed by closedness that applies.
    pub(crate) fn is_open_struct(&self, p: VertexId) -> bool {
        let x = self.store.v(p);
        let allowed = x.allowed();
        if x.status == Status::Final {
            // A bottom has no struct marker. Only close() still closes it.
            if x.err.is_some() || self.finalized_fault(p).is_some() {
                return !allowed
                    .iter()
                    .any(|a| !a.open && self.groups.closes_once(a.group));
            }
            // Selecting a field from an embedding can carry recursive
            // closedness without copying its original closedness group.
            if allowed.is_empty() && x.closed_recursive && x.is_struct {
                return self.explicitly_open(p);
            }
        }
        // A lookup can see the field set before the struct marker is final.
        // Go's IsOpenStruct honors close() immediately, but recursive
        // closedness needs that marker (IsClosedStruct). OpContext.node
        // completes non-rooted operands before lookup.
        // An ellipsis opens only its own conjunct (CUE issue 4496).
        !allowed
            .iter()
            .any(|a| !a.open && self.groups.active(a.group))
            // A literal with only embeddings has no struct marker until its
            // operands resolve. A self lookup can read it in that state too.
            || (!x.is_list
                && !x.in_temp
                && x.status < Status::Finalizing
                && x.extra
                    .as_ref()
                    .is_some_and(|e| e.looked_up && (x.is_struct || !e.structs.is_empty()))
                && allowed.iter().all(|a| !self.groups.closes_once(a.group)))
    }

    /// Go's `OpContext.node` and `value` on a `nil` lookup (see `lookup_arc`) inside an
    /// expression: an incomplete error, no longer a `nil`.
    fn not_nil(&self, b: std::sync::Arc<Bottom>) -> std::sync::Arc<Bottom> {
        match &self.nil_lookup {
            Some(n) if std::sync::Arc::ptr_eq(n, &b) => (*b).clone().arc(),
            _ => b,
        }
    }

    /// Go's `addVertexPositions`: where `p` was declared, by field or by expression.
    pub(super) fn decl_positions(&self, p: VertexId) -> Vec<Pos> {
        (self.store.v(p).conjuncts.iter())
            .filter_map(|c| match c.expr {
                crate::store::ConjExpr::Expr(e) => Some(self.prog.label_pos(e)),
                crate::store::ConjExpr::Value(..) => None,
            })
            .collect()
    }

    /// Go's c.value selects a default and unwraps scalars before formatting
    /// a diagnostic. Only a composite carries all its conjunct positions.
    pub(super) fn operand_positions(
        &self,
        raw: &Value,
        e: ExprId,
        source: Option<VertexId>,
    ) -> Vec<Pos> {
        let mut w = match raw {
            Value::Vertex(w) => *w,
            _ => match source {
                Some(w) => w,
                None => return vec![self.positive_operand_pos(e, None)],
            },
        };
        loop {
            w = self.store.deref(w);
            let x = self.store.v(w);
            if x.is_disjunction
                && let Some(Value::Vertex(d)) = Disjunct::unique_default(x.disjuncts())
            {
                w = *d;
                continue;
            }
            if x.is_struct || x.is_list {
                // A selected Go disjunct has no leaf conjuncts. Our
                // overlay retains the parent's inputs to replay unification.
                if self.is_selected_default(w) {
                    return Vec::new();
                }
                return self.node_positions(w);
            }
            if !x.scalar_pos.is_none() {
                return vec![x.scalar_pos];
            }
            return self.value_pos(w);
        }
    }

    pub(super) fn unresolved_disjunction(&mut self, value: &Value, pos: Pos) -> Bottom {
        let s = self.fmt_value(value);
        let kind = self.kind_of(value).name();
        Bottom::incomplete(format!("unresolved disjunction {s} (type {kind})"))
            .at(pos)
            .primary_if_placed()
    }

    /// Go's `Vertex.ConcreteDefault`. Keep the original value untouched,
    /// including the list constraints and alternatives used by later unifications.
    pub(crate) fn concrete_default(&mut self, v: VertexId) -> Option<VertexId> {
        use crate::kind::DefaultMode;
        let w = self.store.deref(v);
        let x = self.store.v(w);
        if x.err.is_some() {
            return None;
        }
        let selected = if x.is_disjunction {
            let mut defaults = x.disjuncts().iter().filter(|d| d.mode == DefaultMode::Is);
            let first = defaults.next()?;
            let mut result = if defaults.next().is_none() {
                let term = self.value_vertex(first.value.clone());
                let selected =
                    crate::engine::grow_stack(|| self.concrete_default(term)).unwrap_or(term);
                let arm = self.store.v(selected);
                if !arm.has_choices() {
                    return Some(selected);
                }
                // Rust's overlay inherits the original conjuncts. Narrow
                // them so subsequent unification cannot replay other arms.
                arm.clone()
            } else {
                // A tie becomes an ordinary disjunction of the marked alternatives.
                let mut result = x.clone();
                result.extra().disjuncts.retain_mut(|d| {
                    let keep = d.mode == DefaultMode::Is;
                    d.mode = DefaultMode::Maybe;
                    keep
                });
                result
            };
            // Narrow the declaration at the point of use. A reference does
            // not carry its target's disjunction expression. Replaying that
            // target after selection would reintroduce the original choices.
            result.conjuncts.clone_from(&self.store.v(v).conjuncts);
            let mut narrowed = false;
            for c in &mut result.conjuncts {
                if let crate::store::ConjExpr::Expr(e) = &mut c.expr {
                    let term = self.default_expr(*e);
                    narrowed |= term != *e;
                    *e = term;
                }
            }
            if !narrowed && result.has_choices() {
                result.conjuncts.clear();
            }
            result
        } else if x.is_list && !Self::fixed_length_list(x) {
            // list_open records an explicit ellipsis. Open data under
            // @experiment(openlists) without an ellipsis has no default.
            let mut result = x.clone();
            result.list_open = false;
            result.extra().list_len = Some(u32::try_from(result.arcs.len()).unwrap_or(u32::MAX));
            result
        } else {
            return None;
        };
        Some(self.store.push_vertex(selected))
    }

    /// Keep a default's syntax and subsequent unifications consistent with
    /// its evaluated alternatives (Go's `stripNonDefaults`).
    fn default_expr(&mut self, e: ExprId) -> ExprId {
        let ir = match self.prog.ir(e) {
            Ir::Disjunction {
                elems,
                has_defaults: true,
            } => {
                let terms: Vec<_> = elems
                    .iter()
                    .filter(|(_, marked)| *marked)
                    .copied()
                    .collect();
                if let [(term, _)] = terms.as_slice() {
                    return *term;
                }
                Ir::Disjunction {
                    elems: terms,
                    has_defaults: true,
                }
            }
            Ir::Unify(a, b) => {
                let (a, b) = (*a, *b);
                let (x, y) =
                    crate::engine::grow_stack(|| (self.default_expr(a), self.default_expr(b)));
                if (a, b) == (x, y) {
                    return e;
                }
                Ir::Unify(x, y)
            }
            _ => return e,
        };
        let id = self.prog.add(ir, self.prog.pos(e));
        self.prog.exprs[id.0 as usize].syntax = self.prog.exprs[e.0 as usize].syntax;
        if let Some(pos) = self.prog.label_pos.get(&e).copied() {
            self.prog.label_pos.insert(id, pos);
        }
        if let Some(meta) = self.prog.meta.get(&e).cloned() {
            self.prog.meta.insert(id, meta);
        }
        id
    }

    /// The single default (or only) disjunct of an evaluated disjunction.
    pub(crate) fn default_vertex(&mut self, d: VertexId) -> Option<VertexId> {
        let pick = Disjunct::unique_default(self.store.v(d).disjuncts())?.clone();
        Some(self.value_vertex(pick))
    }
}

/// One Unicode scalar insertion, deletion or substitution.
fn one_edit_apart(a: &str, b: &str) -> bool {
    let (mut left, mut right) = (a.chars(), b.chars());
    loop {
        let (a, b) = (left.as_str(), right.as_str());
        match (left.next(), right.next()) {
            (None, None) => return false,
            (x, y) if x == y => {}
            _ => {
                return left.as_str() == right.as_str()
                    || left.as_str() == b
                    || a == right.as_str();
            }
        }
    }
}
