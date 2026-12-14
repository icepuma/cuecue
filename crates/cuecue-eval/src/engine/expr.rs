//! Evaluating expressions to values (operands of operators, calls, conditions).

use std::borrow::Cow;
use std::sync::Arc;

use crate::builtin::{ArgumentForm, FuncId};
use crate::engine::Engine;
use crate::error::{Bottom, Message, MessageArg, MessageNode};
use crate::ir::{ArcType, ExprId, Ir, Pos, UnOp};
use crate::kind::{DefaultMode, Kind};
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, Disjunct, EnvId, Status, VertexId};
use crate::value::Value;

/// The error of a vertex read while it is evaluated and has no value yet; a reference
/// reports it as a cycle with the field it names.
const IN_PROGRESS: &str = "cycle in evaluation";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadMode {
    Scalar,
    Value,
    Concrete,
    ClosedArgument,
    Schema,
    ErrorArgument,
    BottomCheck,
    /// Go's ignore mode looks at scheduled state without running tasks.
    Ignore,
    Selector,
    /// Resolve a conjunct into its destination vertex.
    Resolver(VertexId),
    /// Run the parent tasks of a reserved selector or index.
    Lookup(Label),
    FieldSet,
    ForSource,
    /// Schedule the arc without running its value tasks.
    ArcType,
    DynamicKey,
}

/// The resolved builtin and the expression that supplies the returned value.
#[derive(Clone, Copy)]
pub(super) struct CallOrigin {
    pub func: FuncId,
    pub expr: ExprId,
}

impl Engine {
    /// The disjunct that supplied a concrete scalar argument.
    pub(super) fn selected_scalar_vertex(&self, v: VertexId) -> VertexId {
        let v = self.store.deref(v);
        let node = self.store.v(v);
        match Disjunct::unique_default(node.disjuncts()) {
            Some(Value::Vertex(w)) => self.store.deref(*w),
            _ => v,
        }
    }

    // Go returns the operand of unary plus unchanged. A reference
    // supplies the numeric value's position even through a default.
    pub(super) fn positive_operand_pos(
        &self,
        mut e: ExprId,
        source: Option<VertexId>,
    ) -> crate::ir::Pos {
        while let Ir::Unary { op: UnOp::Pos, x } = *self.prog.ir(e) {
            e = x;
        }
        if let Some(w) = source {
            let at = self.store.v(self.selected_scalar_vertex(w)).scalar_pos;
            if !at.is_none() {
                return at;
            }
        }
        self.prog.pos(e)
    }

    fn scalar_source(&self, v: VertexId) -> Option<ExprId> {
        let node = self.store.v(self.selected_scalar_vertex(v));
        let lit = node.extra.as_ref()?.literal?;
        matches!(self.prog.ir(lit), Ir::Num(_) | Ir::Str(_)).then_some(lit)
    }

    /// Find the source literal of a concrete scalar, following the choices
    /// already made by evaluation and the references that supplied the value.
    pub(crate) fn scalar_literal(
        &mut self,
        arg: ExprId,
        env: EnvId,
        origin: Option<VertexId>,
        value: &Value,
    ) -> Option<ExprId> {
        if !matches!(value, Value::Num(_) | Value::Str(_)) {
            return None;
        }
        let mut pending = std::collections::VecDeque::from([(arg, env, origin)]);
        let mut seen = crate::hash::FxSet::default();
        while let Some((e, env, owner)) = pending.pop_front() {
            match (self.prog.ir(e), value) {
                (Ir::Num(a), Value::Num(b)) if a.compare(b).is_eq() => {
                    return Some(e);
                }
                (Ir::Str(a), Value::Str(b)) if a == b => return Some(e),
                (Ir::Unary { op: UnOp::Pos, x }, _) => {
                    let source = owner.and_then(|v| self.scalar_source(v)).unwrap_or(*x);
                    pending.push_front((source, env, owner));
                }
                (Ir::Unify(a, b), _) => {
                    pending.push_front((*b, env, owner));
                    pending.push_front((*a, env, owner));
                }
                (Ir::Disjunction { elems, .. }, _) => {
                    // Follow the evaluated branch. An alternative that failed
                    // a constraint can contain the very same scalar.
                    let Some(v) = owner else { continue };
                    let selected = self.selected_scalar_vertex(v);
                    if let Some((index, _)) =
                        self.choice(selected, crate::store::DisjKey::Expr(e, 0))
                    {
                        // The evaluator meets ordinary conjuncts before
                        // it processes the alternatives they constrain.
                        pending.push_back((elems[index].0, env, Some(selected)));
                    }
                }
                (Ir::Call { .. }, _) => {
                    if let Some(("close", arg)) = self.closing_call(e) {
                        pending.push_front((arg, env, owner));
                    } else if let Some(lit) = owner.and_then(|v| self.scalar_source(v)) {
                        pending.push_front((lit, env, owner));
                    }
                }
                (
                    Ir::FieldRef { .. }
                    | Ir::Selector { .. }
                    | Ir::LetRef { .. }
                    | Ir::Index { .. }
                    | Ir::ValueRef { .. },
                    _,
                ) => {
                    let source = if e == arg {
                        origin
                    } else {
                        self.resolve(e, env).ok().flatten()
                    };
                    let Some(v) = source else { continue };
                    if !seen.insert(v) {
                        continue;
                    }
                    let node = self.store.v(v);
                    for c in node.conjuncts.iter().rev() {
                        if let ConjExpr::Expr(x) = c.expr {
                            pending.push_front((x, c.env, Some(v)));
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Evaluates an expression to a value. Structs, lists and disjunctions are returned as
    /// vertices; errors as [`Value::Bottom`].
    pub(crate) fn eval_expr(&mut self, e: ExprId, env: EnvId) -> Value {
        self.eval_with_source(e, env, ReadMode::Value, &mut None)
    }

    /// Go's scalarKnown permits a read before constraint tasks finish.
    pub(super) fn eval_scalar(&mut self, e: ExprId, env: EnvId) -> Value {
        self.eval_with_source(e, env, ReadMode::Scalar, &mut None)
    }

    pub(super) fn eval_with_source(
        &mut self,
        e: ExprId,
        env: EnvId,
        mode: ReadMode,
        source: &mut Option<VertexId>,
    ) -> Value {
        self.eval_argument(e, env, mode, &mut None, source)
    }

    /// Go's concrete requests concreteKnown for an operator operand.
    pub(crate) fn eval_operand(&mut self, e: ExprId, env: EnvId) -> Value {
        crate::engine::grow_stack(|| self.eval_expr_inner(e, env, ReadMode::Concrete))
    }

    /// Keep the resolved builtin and scalar source. Resolving an inline
    /// selector again creates a different, unprocessed vertex.
    pub(super) fn eval_argument(
        &mut self,
        arg: ExprId,
        env: EnvId,
        mode: ReadMode,
        callee: &mut Option<CallOrigin>,
        source: &mut Option<VertexId>,
    ) -> Value {
        crate::engine::grow_stack(|| self.eval_traced(arg, env, mode, callee, source, &mut false))
    }

    pub(super) fn eval_expr_inner(&mut self, e: ExprId, env: EnvId, mode: ReadMode) -> Value {
        self.eval_traced(e, env, mode, &mut None, &mut None, &mut false)
    }

    // A diagnostic needs to know which builtin produced the value, including
    // calls through aliases. Resolving the callee twice can run user code twice.
    // Keep the vertex that supplied an argument even when reading its
    // concrete value strips the vertex from the result.
    fn eval_traced(
        &mut self,
        e: ExprId,
        env: EnvId,
        mode: ReadMode,
        callee: &mut Option<CallOrigin>,
        source: &mut Option<VertexId>,
        recorded: &mut bool,
    ) -> Value {
        if let Err(b) = self.step() {
            return Value::Bottom(b);
        }
        let pos = self.prog.pos(e);
        let v = match self.prog.ir(e) {
            Ir::Top => Value::Top,
            Ir::NoShare => {
                let mut err = Bottom::eval("no sharing").primary();
                err.path = Some(Vec::new());
                Value::bottom(err)
            }
            Ir::Bottom(msg) => {
                let mut b = Bottom::new(
                    crate::error::ErrCode::LegacyUser,
                    msg.as_deref()
                        .unwrap_or("explicit error (_|_ literal) in source"),
                );
                // Go reports a `_|_` literal without a path, at the literal (compile's
                // `errors.Newf(n.Pos(), …)`).
                if msg.is_none() {
                    b.path = Some(Vec::new());
                    b = b.at(pos).primary();
                }
                Value::bottom(b)
            }
            Ir::Null => Value::Null,
            Ir::Bool(b) => Value::Bool(*b),
            Ir::Num(n) => Value::Num(n.clone()),
            Ir::Str(s) => Value::Str(s.clone()),
            Ir::Bytes(b) => Value::Bytes(b.clone()),
            // A remade NodeLink keeps its reference path even when a failed
            // lexical frame contributes no fields. Host values enter as ConjExpr::Value.
            Ir::Vertex(v) if self.fault(*v).is_some() => Value::Top,
            Ir::Vertex(v) => Value::Vertex(*v),
            Ir::Basic(k) => Value::Basic(*k),
            Ir::Builtin(f) => Value::Func(*f, None),
            Ir::Outer { up, x } => {
                let (up, x) = (*up, *x);
                let env = self.env_up(env, up);
                crate::engine::grow_stack(|| self.eval_expr_inner(x, env, mode))
            }
            Ir::LabelRef { up } => {
                let env = self.env_up(env, *up);
                match self.store.env(env).label {
                    Some(l) => Value::str(&l.name(&self.int)),
                    // Go: no label here (the reference is outside its field) reads as `string`.
                    None => Value::Basic(Kind::STRING),
                }
            }
            Ir::Struct(_)
            | Ir::List { .. }
            | Ir::Unify(..)
            | Ir::Disjunction { .. }
            | Ir::Open(_) => self.eval_inline(e, env, pos, source),
            Ir::FieldRef { .. }
            | Ir::Selector { .. }
            | Ir::Index { .. }
            | Ir::LetRef { .. }
            | Ir::ValueRef { .. }
            | Ir::SelfRef
            | Ir::Import(_) => match self
                .resolve_ref(e, env, Some(mode))
                .inspect(|w| *source = *w)
            {
                // Go's `unifyNode`: a finalized value whose field failed is that error.
                Ok(Some(w)) if let Some(b) = self.operand_fault(w, mode) => Value::Bottom(b),
                // Go evalStateCI: a concrete operand outside an evaluating
                // disjunct cannot read the speculative value of that disjunct.
                Ok(Some(w))
                    if matches!(mode, ReadMode::Concrete | ReadMode::ClosedArgument)
                        && self.disjunct_of.contains_key(&w)
                        && self.parked.last().is_none_or(|c| {
                            self.store.v(c.v).is_disjunct || self.store.v(c.v).scalar.is_none()
                        })
                        && self.store.v(w).scalar.is_none() =>
                {
                    // A concrete read first needs scalarKnown. Remember
                    // the external task that tried to select a default.
                    if mode == ReadMode::Concrete
                        && let Some(reader) = self.parked.last()
                    {
                        self.store
                            .vm(w)
                            .extra()
                            .default_attempt
                            .get_or_insert(reader.v);
                    }
                    let mut b = Bottom::new(
                        crate::error::ErrCode::Cycle,
                        format!("unresolved disjunction: {}", self.fmt_expr(e)),
                    );
                    b.deferred().disjunction = Some(w);
                    b.path = self.parked.last().map(|c| self.err_path(c.v));
                    Value::bottom(b.at(pos).primary_if_placed())
                }
                Ok(Some(w))
                    if mode == ReadMode::Schema
                        && self.store.v(self.store.deref(w)).status == Status::Expanding =>
                {
                    Value::Vertex(w)
                }
                Ok(Some(w)) if mode == ReadMode::ForSource => {
                    self.read_operand(self.field_source(w, env), mode, pos)
                }
                Ok(Some(w)) => match self.read_operand(w, mode, pos) {
                    // A completed lookup keeps the path of the failed
                    // selector when another expression reads its value.
                    Value::Bottom(mut b)
                        if mode == ReadMode::Concrete
                            && b.code == crate::error::ErrCode::Cycle
                            && b.path.is_none()
                            && self.store.v(self.store.deref(w)).status == Status::Final =>
                    {
                        Arc::make_mut(&mut b).path = Some(self.err_path(w));
                        Value::Bottom(b)
                    }
                    // Go's `evalStateCI`: a field still being evaluated, without a value yet,
                    // is a cycle with the field referred to. So is one whose evaluation only
                    // waits on a cycle (`a: b + 100, b: a - 100`): it is not finalized, and
                    // Go's task for it yields rather than settling on that error.
                    Value::Bottom(b)
                        if b.code == crate::error::ErrCode::Cycle
                            && !b.is_unplaced_cycle()
                            && self.cycle_pending(w) =>
                    {
                        let target = self.store.deref(w);
                        // A suspended resolver waiting on this reader's
                        // field set still needs scalarKnown, just like
                        // one that has not yielded yet.
                        let suspended = mode == ReadMode::Concrete
                            && self
                                .parked
                                .last()
                                .is_some_and(|c| self.waits_for_field(target, c.v));
                        let expanding = self.store.v(target).status == Status::Expanding
                            && matches!(
                                mode,
                                ReadMode::Concrete | ReadMode::ClosedArgument | ReadMode::Scalar
                            );
                        if (suspended || expanding)
                            && let Some(reader) = self.parked.last_mut()
                        {
                            reader.operand_waits.push((target, pos, mode));
                        }
                        // The comparison finalizes the selected member. A
                        // failed lookup inside it keeps its own source,
                        // even when that member shares its value.
                        if mode == ReadMode::BottomCheck
                            && b.deferred.as_ref().is_some_and(|d| d.lookup_node.is_some())
                        {
                            let mut err = b;
                            Arc::make_mut(&mut err).path = Some(self.err_path(w));
                            return Value::Bottom(err);
                        }
                        // An alias can reach a live schema only after
                        // read_operand has started the alias's resolver.
                        if mode == ReadMode::Schema {
                            // A pending filter can use the schema while its
                            // resolver still runs. A suspended failure is
                            // part of the pattern constraint itself.
                            if self.store.v(self.store.deref(w)).status == Status::Expanding {
                                return Value::Vertex(w);
                            }
                            return Value::Bottom(b);
                        }
                        let mut cycle = Bottom::new(
                            crate::error::ErrCode::Cycle,
                            format!("cycle with field: {}", self.fmt_expr(e)),
                        )
                        .at(pos)
                        .primary_if_placed();
                        cycle.path = self.parked.last().map(|c| self.err_path(c.v));
                        if mode == ReadMode::Concrete {
                            cycle.deferred().concrete_cycle = true;
                        } else if mode == ReadMode::FieldSet && self.resolver_running(w) {
                            cycle.deferred().value_wait = Some(w);
                        }
                        if self.store.v(target).failed_cycle() {
                            cycle.children.push(b);
                        }
                        if suspended
                            || self
                                .store
                                .v(target)
                                .extra
                                .as_ref()
                                .is_some_and(|s| s.scalar_frozen)
                            || (mode == ReadMode::Concrete && self.resolver_running(target))
                        {
                            let state = self.store.vm(target).extra();
                            // Further readers see the same frozen failure,
                            // including the path of the original reader.
                            Value::Bottom(
                                state
                                    .frozen_cycle
                                    .get_or_insert_with(|| cycle.arc())
                                    .clone(),
                            )
                        } else {
                            Value::bottom(cycle)
                        }
                    }
                    v => v,
                },
                Ok(None) => Value::Top,
                Err(mut b) => {
                    *recorded = true;
                    // forSource adds the resolver's bottom a second time.
                    // CombineErrors keeps its diagnostics but drops Node.
                    if mode == ReadMode::ForSource && b.deferred.is_some() {
                        Arc::make_mut(&mut b).clear_lookup_node();
                    }
                    Value::Bottom(b)
                }
            },
            Ir::Interpolation { .. } => self.interpolate(e, env, None),
            Ir::Unary { op, x } => {
                let (op, x) = (*op, *x);
                let tok = match op {
                    UnOp::Neg => "-",
                    UnOp::Pos => "+",
                    UnOp::Not => "!",
                };
                if let Some(b) = self.concrete_impossible(tok, x) {
                    *recorded = true;
                    return b;
                }
                // Unary plus returns its operand, including the selected
                // source. Other unary operators compute a new value.
                let xv = if op == UnOp::Pos {
                    self.eval_with_source(x, env, ReadMode::Scalar, source)
                } else {
                    self.eval_scalar(x, env)
                };
                *recorded = matches!(xv, Value::Bottom(_));
                self.unary(op, &xv, x, e)
            }
            Ir::Bound { op, x } => {
                let (op, x) = (*op, *x);
                self.bound_expr(op, x, env, pos)
            }
            Ir::Binary { op, x, y } => {
                let (op, x, y) = (*op, *x, *y);
                self.binary(op, x, y, env, pos)
            }
            Ir::Call { func, args, .. } => {
                let (func, args) = (*func, args.clone());
                self.call(e, func, &args, env, pos, (callee, source, recorded))
            }
            Ir::Func(_) => self.func_value(e, env),
            Ir::Slice { x, lo, hi } => {
                let (x, lo, hi) = (*x, *lo, *hi);
                self.slice(x, lo, hi, env, pos)
            }
        };
        if let Err(b) = self.check_scalar_size(&v) {
            return Value::Bottom(b);
        }
        match v {
            // Keep an explicit primary location, including a value with no
            // source. Go's wrapCycleError also leaves structural cycles alone.
            Value::Bottom(b)
                if !b.primary
                    && b.pos.is_empty()
                    && b.children.is_empty()
                    && !b.is_unplaced_cycle()
                    && b.code != crate::error::ErrCode::StructuralCycle =>
            {
                Value::Bottom(Arc::new((*b).clone().at(pos)))
            }
            v => v,
        }
    }

    /// Evaluates a composite expression in a fresh vertex below the scope's vertex. The same
    /// expression recurring among its ancestors is an inline structural cycle (`f: out: (f &
    /// {}).out`), which would otherwise recurse forever.
    fn eval_inline(
        &mut self,
        e: ExprId,
        env: EnvId,
        pos: crate::ir::Pos,
        source: &mut Option<VertexId>,
    ) -> Value {
        match self.temp_inline(e, env, pos) {
            Ok(t) => {
                *source = Some(t);
                // DisjunctionExpr.evaluate finalizes even for scalar reads.
                if matches!(self.prog.ir(e), Ir::Disjunction { .. }) {
                    self.finalize(t);
                    return self.value_of(t);
                }
                // Go's BinaryExpr.evaluate completes conjunctions nested in a
                // dynamic scope. An ordinary selector only needs the arcs.
                let scope = self.store.deref(self.store.env(env).vertex);
                if !matches!(self.prog.ir(e), Ir::Unify(..)) {
                    return self.value_of(t);
                }
                let outer = self.operand_source.replace((t, pos));
                let dynamic = self
                    .store
                    .v(scope)
                    .extra
                    .as_ref()
                    .is_some_and(|x| x.temp_of.is_some());
                if self.in_bottom_check || (dynamic && !self.in_for_source) {
                    self.finalize(t);
                }
                let value = self.value_of(t);
                self.operand_source = outer;
                value
            }
            Err(b) => b,
        }
    }

    /// The vertex evaluating the inline expression `e` (Go's `newInlineVertex`), or the
    /// structural cycle evaluating it again would be.
    fn temp_inline(
        &mut self,
        e: ExprId,
        env: EnvId,
        pos: crate::ir::Pos,
    ) -> Result<VertexId, Value> {
        let parent = self.store.env(env).vertex;
        // Go's makeAnonymousConjunct carries the caller's references
        // into a conjunction. detect_cycle then checks its operands.
        let refs = self
            .parked
            .last()
            .filter(|_| matches!(self.prog.ir(e), Ir::Unify(..)))
            .map_or(crate::store::RefId(0), |c| {
                c.resolver.map_or(c.expr_refs, |r| r.1)
            });
        let mut cur = Some(parent);
        let mut chain_step = false;
        while let Some(c) = cur {
            let x = self.store.v(c);
            let next = x.parent;
            if x.extra.as_ref().is_some_and(|x| x.temp_of == Some(e))
                && self.same_inline_site(parent, c)
            {
                let envs = [env, x.conjuncts[0].env];
                // A scalar expression may apply a new template through
                // the same reference. Its inherited chain guards re-entry
                // once the template binding is resolved.
                if refs.0 != 0
                    && let Ir::Unify(template, _) = *self.prog.ir(e)
                    && let [Some(a), Some(b)] =
                        envs.map(|scope| self.inline_ref_target(template, scope, &mut 64))
                    && (a != b
                        || self.has_disjunct_conjunct(a)
                        || (self.cycle_refs.is_none() && self.repeated_template(template, a, refs)))
                {
                    cur = next;
                    continue;
                }
                // Once the selector has stepped to the next binding,
                // earlier calls in this chain need only compare inputs.
                chain_step = chain_step || self.inline_chain_step(parent, c, e);
                if self.distinct_inputs(e, envs, 0, chain_step) {
                    cur = next;
                    continue;
                }
                // Go's newInlineVertex has no parent. The path of a cycle in
                // a field copied from one is handled in detect_cycle instead.
                let mut b = Bottom::new(crate::error::ErrCode::StructuralCycle, "structural cycle");
                let (source, path) = if let Some(ctx) = self.parked.last()
                    && self
                        .store
                        .v(parent)
                        .extra
                        .as_ref()
                        .is_none_or(|x| x.temp_of.is_none())
                    && let Some((selector, _)) = ctx.resolver
                    && let Some(sel) = self.inline_selector(selector, e)
                {
                    (self.prog.pos(sel), self.err_path(ctx.v))
                } else {
                    (pos, Vec::new())
                };
                b.path = Some(path);
                return Err(Value::bottom(b.at(source).primary_if_placed()));
            }
            cur = next;
        }

        let t = self.temp_vertex(ConjExpr::Expr(e), env);
        // ListLit.evaluate carries the active cycle into every element.
        // In particular a recursive optional schema that has already gone
        // around once must not become optional again in a fresh list.
        if matches!(self.prog.ir(e), Ir::List { .. })
            && let Some(ctx) = self.parked.last()
        {
            let close = &mut self.store.vm(t).conjuncts[0].close;
            close.refs = ctx.resolver.map_or(ctx.expr_refs, |r| r.1);
            close.cycle = ctx.expr_cycle;
        } else if refs.0 != 0 {
            let close = &mut self.store.vm(t).conjuncts[0].close;
            close.refs = refs;
            if self.cycle_refs.is_some() {
                close.cycle = crate::store::CycleType::Cyclic;
            }
        }
        self.store.set_parent(t, Some(parent));
        self.store.vm(t).is_disjunct = true; // not part of paths
        self.store.mark_temp(t, e);
        self.stat_inline(t);
        Ok(t)
    }

    // A selector resolving the same template again is checked by
    // detect_cycle when the template is inserted. Let it propagate the
    // cycle to the next selection before stopping a cyclic instantiation.
    fn repeated_template(
        &self,
        template: ExprId,
        target: VertexId,
        mut refs: crate::store::RefId,
    ) -> bool {
        while refs.0 != 0 {
            let r = self.refs[refs.0 as usize];
            if r.x == template && r.arc == target {
                return true;
            }
            refs = r.next;
        }
        false
    }

    fn inline_selector(&self, mut sel: ExprId, base: ExprId) -> Option<ExprId> {
        while let Ir::Selector { x, .. } | Ir::Index { x, .. } = *self.prog.ir(sel) {
            if x == base {
                return Some(sel);
            }
            sel = x;
        }
        None
    }

    /// A selector can step through different bindings of the same expression.
    /// Let `detect_cycle` compare the new operands with the earlier ones once
    /// the selection resolves (Go's detectCycle chainStep).
    fn inline_chain_step(&self, parent: VertexId, previous: VertexId, e: ExprId) -> bool {
        let Some(ctx) = self.parked.last() else {
            return false;
        };
        let Some((selector, mut r)) = ctx.resolver else {
            return false;
        };
        if self.inline_selector(selector, e).is_none() {
            return false;
        }
        let v = self.store.deref(ctx.v);
        let scope = self.store.deref(parent);
        // A dynamic conjunction finalizes its own fields before the
        // selecting resolver can record the arc in its reference chain.
        if scope == previous
            && self.store.v(v).parent == Some(previous)
            && self.store.v(previous).status == Status::Finalizing
        {
            return true;
        }
        while r.0 != 0 {
            let n = self.refs[r.0 as usize];
            if n.x == selector
                && self.store.deref(n.node) == v
                && self.is_ancestor(previous, n.arc)
                && (scope == v || scope == self.store.deref(previous))
            {
                return true;
            }
            r = n.next;
        }
        false
    }

    /// Before the new operand has expanded, only references to outer bindings
    /// can establish progress. Embedded references count the literal as a scope.
    fn distinct_inputs(&mut self, e: ExprId, scopes: [EnvId; 2], depth: u32, step: bool) -> bool {
        crate::engine::grow_stack(|| match *self.prog.ir(e) {
            Ir::Unify(a, b) => {
                self.distinct_inputs(a, scopes, depth, step)
                    || self.distinct_inputs(b, scopes, depth, step)
            }
            Ir::Struct(sid) => {
                for i in 0..self.prog.strukt(sid).decls.len() {
                    if let crate::ir::Decl::Embed(x) | crate::ir::Decl::Field { value: x, .. } =
                        self.prog.strukt(sid).decls[i]
                        && self.distinct_inputs(x, scopes, depth + 1, step)
                    {
                        return true;
                    }
                }
                false
            }
            _ => {
                let [Some(a), Some(b)] =
                    scopes.map(|env| self.inline_target_at(e, env, depth, &mut 64))
                else {
                    return false;
                };
                if a == b {
                    return false;
                }
                // A let keeps the same expression at each level, even
                // when it selects a different value in the next scope.
                if matches!(self.prog.ir(e), Ir::LetRef { .. })
                    && [a, b].iter().all(|&v| {
                        self.store.v(v).status == Status::Final && self.fault(v).is_none()
                    })
                {
                    return !self.same_value(&Value::Vertex(a), &Value::Vertex(b));
                }
                // A loop's value binding forwards to the item. Different
                // iterations may select the same template on different nodes.
                let binding = |v| {
                    let x = self.store.v(v);
                    x.conjuncts.is_empty() && x.forward.is_some()
                };
                if !(step || binding(a) && binding(b)) {
                    return false;
                }
                let a = self.follow_inline_ref(a, &mut 64);
                let b = self.follow_inline_ref(b, &mut 64);
                let inputs = |v| {
                    self.store.v(v).conjuncts.iter().map(|c| match c.expr {
                        ConjExpr::Expr(x) => Some((x, self.inline_ref_target(x, c.env, &mut 64))),
                        ConjExpr::Value(..) => None,
                    })
                };
                a != b && inputs(a).ne(inputs(b))
            }
        })
    }

    /// Go's inlineRoots: two selections along the same labels, into separate
    /// instantiations of one expression. Our inline vertices retain a parent.
    pub(super) fn inline_roots(
        &self,
        mut a: VertexId,
        mut b: VertexId,
    ) -> Option<(VertexId, VertexId, ExprId)> {
        while a != b {
            let (x, y) = (self.store.v(a), self.store.v(b));
            if !x.in_temp || !y.in_temp {
                break;
            }
            let left = x.extra.as_ref().and_then(|e| e.temp_of);
            let right = y.extra.as_ref().and_then(|e| e.temp_of);
            if left.is_some() || right.is_some() {
                let expr = left?;
                return (right == Some(expr) && x.conjuncts.len() == 1 && y.conjuncts.len() == 1)
                    .then_some((a, b, expr));
            }
            if x.label != y.label {
                break;
            }
            a = x.parent?;
            b = y.parent?;
        }
        None
    }

    /// Go's sameOperands. Compare the argument arcs of each struct literal
    /// and the targets of the templates it embeds, without evaluating them.
    pub(super) fn same_inline_operands(
        &mut self,
        a: VertexId,
        b: VertexId,
        e: ExprId,
        envs: [EnvId; 2],
    ) -> bool {
        use crate::ir::Decl;
        crate::engine::grow_stack(|| match *self.prog.ir(e) {
            Ir::Top => true,
            Ir::Unify(x, y) => {
                self.same_inline_operands(a, b, x, envs) && self.same_inline_operands(a, b, y, envs)
            }
            Ir::Struct(sid) => {
                let [a, b] = [a, b].map(|v| self.store.deref(v));
                let scope = |v| {
                    let structs = &self.store.v(v).extra.as_ref()?.structs;
                    structs.iter().find(|r| r.sid == sid).map(|r| r.env)
                };
                let (Some(x), Some(y)) = (scope(a), scope(b)) else {
                    return false;
                };
                for i in 0..self.prog.strukt(sid).decls.len() {
                    let same = match self.prog.strukt(sid).decls[i] {
                        Decl::Field { label, .. } => self.same_inline_argument(
                            self.store.arc(a, label),
                            self.store.arc(b, label),
                        ),
                        Decl::Embed(xpr) => self.same_inline_operands(a, b, xpr, [x, y]),
                        _ => false,
                    };
                    if !same {
                        return false;
                    }
                }
                true
            }
            _ => self.same_inline_argument(
                self.inline_ref_target(e, envs[0], &mut 64),
                self.inline_ref_target(e, envs[1], &mut 64),
            ),
        })
    }

    fn same_inline_argument(&mut self, a: Option<VertexId>, b: Option<VertexId>) -> bool {
        let (Some(a), Some(b)) = (a, b) else {
            return false;
        };
        let [a, b] = [a, b].map(|v| self.follow_inline_ref(v, &mut 64));
        a == b
            || [a, b].iter().all(|&v| {
                let x = self.store.v(v);
                x.status == Status::Final && x.err.is_none()
            }) && self.same_value(&Value::Vertex(a), &Value::Vertex(b))
    }

    /// Go's followReferences follows a single reference and any number of
    /// top conjuncts. Share the bound with selectors to stop reference loops.
    fn follow_inline_ref(&self, mut v: VertexId, remaining: &mut u32) -> VertexId {
        while *remaining != 0 {
            *remaining -= 1;
            v = self.store.deref(v);
            let mut reference = None;
            for c in &self.store.v(v).conjuncts {
                let ConjExpr::Expr(e) = c.expr else {
                    return v;
                };
                if !matches!(self.prog.ir(e), Ir::Top) && reference.replace((e, c.env)).is_some() {
                    return v;
                }
            }
            let Some((e, env)) = reference else { break };
            let Some(w) = self.inline_ref_target(e, env, remaining) else {
                break;
            };
            if w == v {
                break;
            }
            v = w;
        }
        v
    }

    fn inline_ref_target(&self, e: ExprId, env: EnvId, remaining: &mut u32) -> Option<VertexId> {
        self.inline_target_at(e, env, 0, remaining)
    }

    /// The unexpanded literal scopes have no fields yet. Skip them when
    /// looking up outer bindings without creating temporary environments.
    fn inline_target_at(
        &self,
        e: ExprId,
        env: EnvId,
        depth: u32,
        remaining: &mut u32,
    ) -> Option<VertexId> {
        match *self.prog.ir(e) {
            Ir::FieldRef { up, label } => {
                let p = self
                    .store
                    .env(self.env_up(env, up.checked_sub(depth)?))
                    .vertex;
                self.store.arc(self.store.deref(p), label)
            }
            Ir::LetRef { up, id } => {
                let scope = self.env_up(env, up.checked_sub(depth)?);
                let parent = self.store.deref(self.store.env(scope).vertex);
                // A MultiLet has a different value in each iteration.
                let arc = self
                    .store
                    .v(parent)
                    .let_arcs()
                    .iter()
                    .find(|l| l.id == id)?;
                self.let_memo.get(&(arc.env?, id)).copied()
            }
            Ir::Selector { x, label } if *remaining > 0 => {
                *remaining -= 1;
                let p = self.inline_target_at(x, env, depth, remaining)?;
                self.store.arc(self.follow_inline_ref(p, remaining), label)
            }
            _ => None,
        }
    }

    /// Go's instantiatedWithin. The same call made beside a previous call
    /// can consume its result. Only a call made inside it is a re-entry.
    pub(super) fn instantiated_within(&self, env: EnvId, previous: VertexId) -> bool {
        let previous = self.store.deref(previous);
        let mut scope = Some(env);
        while let Some(e) = scope {
            let frame = self.store.env(e);
            let mut arc = Some(frame.vertex);
            while let Some(v) = arc {
                if self.store.deref(v) == previous {
                    return true;
                }
                let x = self.store.v(v);
                if x.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                    break;
                }
                arc = x.parent;
            }
            scope = frame.up;
        }
        false
    }

    /// Whether evaluating an inline expression in scope `p`, below an earlier evaluation `t`
    /// of the same expression, repeats it: `p` sits in `t` where `t`'s own scope sits in the
    /// configuration (`f: a: out: (f & {}).a.out`). A scope elsewhere in `t` binds other
    /// values and only recurses as far as they do.
    fn same_inline_site(&self, p: VertexId, t: VertexId) -> bool {
        let mut rel = Vec::new();
        let mut cur = Some(p);
        while let Some(c) = cur
            && c != t
        {
            let x = self.store.v(c);
            // Inside a disjunct the bindings are still unsettled: assume the worst.
            if x.is_disjunct && x.extra.as_ref().is_none_or(|e| e.temp_of.is_none()) {
                return true;
            }
            rel.push(x.label);
            cur = x.parent;
        }
        let mut abs = self.store.v(t).parent;
        for l in rel {
            match abs {
                Some(a) if self.store.v(a).label == l => abs = self.store.v(a).parent,
                _ => return false,
            }
        }
        true
    }

    /// Whether `w` is not finalized and failed only with a cycle (Go: still `evaluating`, its
    /// task waiting, with no value that breaks the cycle).
    fn cycle_pending(&self, w: VertexId) -> bool {
        let w = self.store.deref(w);
        // A task waiting only on its own scalar has closed the cycle.
        // Its caller sees the existing error at the cycle entry.
        if self
            .cycle_waits
            .get(&w)
            .is_some_and(|wait| wait.reads.iter().all(|&read| read == (w, None)))
        {
            return false;
        }
        let x = self.store.v(w);
        if x.failed_cycle() {
            return x.status < Status::Final
                && x.err
                    .as_ref()
                    .and_then(|b| b.deferred.as_ref()?.disjunction)
                    .is_some_and(|v| self.disjunct_of.contains_key(&v));
        }
        x.status == Status::Expanding
            || (x.status < Status::Final
                && x.scalar.is_none()
                && x.err
                    .as_ref()
                    .is_some_and(|e| e.code == crate::error::ErrCode::Cycle))
    }

    // evalStateCI returns an existing child bottom directly in scalar
    // mode. forSource adds that same bottom again, so CombineErrors
    // retains its diagnostic but drops the ChildError flag.
    fn operand_fault(&self, w: VertexId, mode: ReadMode) -> Option<Arc<Bottom>> {
        let mut b = self.finalized_fault(w)?;
        if mode == ReadMode::Scalar {
            Arc::make_mut(&mut b).child_error = true;
        }
        Some(b)
    }

    fn read_operand(&mut self, w: VertexId, mode: ReadMode, pos: crate::ir::Pos) -> Value {
        self.record_read(w, None);
        if self.running_comp.is_some() {
            self.run_parent_tasks(w, matches!(mode, ReadMode::FieldSet | ReadMode::ForSource));
        }
        // Builtin arguments freeze fieldSetKnown on the active
        // alternative, even when a sibling requests the fields.
        if mode == ReadMode::FieldSet
            && let Some(&(active, _)) = self.disjunct_of.get(&w).and_then(|ds| ds.last())
        {
            return self.current_value(active);
        }
        if mode == ReadMode::Ignore {
            let target = self.store.deref(w);
            self.schedule_arc(target);
            let x = self.store.v(target);
            if x.status < Status::Expanded && x.err.is_none() && x.scalar.is_none() {
                return Value::Bottom(crate::error::CYCLE_PLACEHOLDER.clone());
            }
            return self.expanded_value(target);
        }
        if matches!(mode, ReadMode::Scalar | ReadMode::Concrete) {
            let target = self.store.deref(w);
            let x = self.store.v(target);
            // Replaying the reader in another disjunct must see the scalar
            // that scheduled the check, even if a sibling ran it already.
            if let Some(scalar) = &x.scalar
                && x.err.is_some()
                && let Some(reader) = self.parked.last()
                && self.store.v(reader.v).deferred_reads().contains(&target)
            {
                return scalar.clone();
            }
            if x.status == Status::Expanding && x.scalar.is_none() {
                if x.extra.as_ref().is_some_and(|e| e.scalar_frozen)
                    && x.kind == Kind::TOP
                    && x.constraints().is_empty()
                    && x.err.is_none()
                    && self.parked.iter().any(|c| c.v == target && !c.has_top)
                {
                    return Value::bottom(Bottom::new(crate::error::ErrCode::Cycle, IN_PROGRESS));
                }
                if x.err.as_ref().is_some_and(|b| !b.is_incomplete())
                    || x.extra.as_ref().is_some_and(|e| e.scalar_frozen)
                {
                    return self.current_value(target);
                }
                // A scalar read starts the other tasks before freezing a type
                // or bound. A queued task can still supply a concrete value.
                self.run_unstarted(target, pos);
                if self.attempt_only && mode == ReadMode::Concrete {
                    self.run_active_disjunction(target);
                }
                let x = self.store.v(target);
                if mode == ReadMode::Concrete
                    && x.is_struct
                    && self.parked.last().is_some_and(|c| c.v == target)
                {
                    return self.current_value(target);
                }
                if x.err.is_none()
                    && !x.is_struct
                    && !x.is_list
                    && !x.is_disjunction
                    && let Some(ctx) = self.parked.iter().rev().find(|c| c.v == target)
                    && !self.attempt_only
                    && ctx.resolver.is_none()
                    && ctx.disjunctions.is_empty()
                    && (x.kind != Kind::TOP || ctx.has_top || !x.constraints().is_empty())
                {
                    self.store.vm(target).extra().scalar_frozen = true;
                    return self.current_value(target);
                }
            }
        }
        if matches!(
            mode,
            ReadMode::FieldSet | ReadMode::ForSource | ReadMode::ErrorArgument
        ) {
            let target = self.store.deref(w);
            let x = self.store.v(target);
            if x.status == Status::Expanding && x.err.is_none() {
                if mode != ReadMode::ErrorArgument && x.kind == Kind::LIST && !x.is_list {
                    // Both builtins and loops need the list shape. Another
                    // conjunct can supply it before this comprehension yields.
                    self.run_unstarted(target, pos);
                    return self.current_value(target);
                }
                if mode == ReadMode::ErrorArgument && x.is_struct {
                    return Value::Vertex(target);
                }
                if mode == ReadMode::FieldSet {
                    // A final argument read can use its own known fields.
                    // An attempted read still sees the cycle placeholder
                    // until a scalar or list has supplied a value.
                    if self.attempt_only
                        && self.task_running(target)
                        && x.scalar.is_none()
                        && !x.is_list
                    {
                        return Value::Bottom(crate::error::CYCLE_PLACEHOLDER.clone());
                    }
                    if self.parked.last().is_some_and(|c| c.v == target)
                        || self.running_comp.is_some_and(|(v, ..)| v == target)
                    {
                        return self.current_value(target);
                    }
                }
            }
        }
        if mode == ReadMode::Scalar
            && let Some(reader) = self.parked.last().map(|c| c.v)
            && self.store.v(reader).is_disjunct
        {
            let state = self.store.v(reader).extra.as_deref();
            let partial = state.is_some_and(|e| e.attempt_only);
            // Partial products cannot force a scalar from an unresolved
            // disjunction. Its owner still reports the failed bound.
            let held = state.is_some_and(|e| e.scalar_waits.contains(&w));
            let x = self.store.v(w);
            if held
                || (partial
                    && x.is_disjunction
                    && Disjunct::unique_default(x.disjuncts()).is_none())
            {
                if !held {
                    self.store.vm(reader).extra().scalar_waits.push(w);
                }
                self.waits += 1;
                return Value::bottom(Bottom::new(crate::error::ErrCode::Cycle, IN_PROGRESS));
            }
            if let Some(&(dv, _)) = self.disjunct_of.get(&w).and_then(|ds| ds.last())
                && self.store.v(dv).err.is_none()
                && let Some(scalar) = self.store.v(dv).scalar.clone()
                && self.store.v(w).scalar.is_none()
            {
                // Final reads freeze the first choice. An attempt-only
                // task can still yield to another product.
                let owner = self.store.vm(w).extra();
                if owner.default_attempt.is_none() || partial {
                    owner.default_attempt = Some(reader);
                }
                if !partial {
                    return scalar;
                }
                self.store.vm(reader).extra().scalar_waits.push(w);
            }
        }
        if matches!(
            mode,
            ReadMode::ForSource | ReadMode::Concrete | ReadMode::Scalar
        ) {
            // Go's unifyNode (for sources) and evalStateCI (operands)
            // both keep the expression as the active diagnostic source.
            let outer = self.operand_source.replace((self.store.deref(w), pos));
            if mode == ReadMode::ForSource {
                self.process_ref(w, Some(mode));
            } else {
                self.expand_to(w, Some(mode));
            }
            self.operand_source = outer;
            if mode == ReadMode::ForSource {
                let target = self.store.deref(w);
                if let Some(value) = self.fields_known_source(target) {
                    return value;
                }
                // forSource unifies to fieldSetKnown in finalize mode.
                // A failed field set is now the base value. An active
                // cycle can still be resumed by its producer.
                let node = self.store.v(target);
                if node.status == Status::Expanded
                    && node.err.is_some()
                    && !self.cycle_waits.contains_key(&target)
                {
                    self.store.vm(target).extra().field_set_failed = true;
                }
            }
        } else {
            self.expand_to(w, Some(mode));
        }
        if matches!(mode, ReadMode::ErrorArgument | ReadMode::Scalar) {
            let target = self.store.deref(w);
            if self.store.v(target).has_deferred_tasks() {
                if mode == ReadMode::ErrorArgument {
                    return Value::Vertex(target);
                }
                // A scalar read can finish before a comprehension fills
                // the reserved fields. Preserve their live values.
                if self.store.v(target).scalar.is_none() {
                    let snapshot = self.message_value(target);
                    return self.current_value(snapshot);
                }
            }
        }
        if mode == ReadMode::DynamicKey {
            let w = self.store.deref(w);
            let x = self.store.v(w);
            // An embedded self lookup can leave the vertex waiting on its own
            // fields. Its partial value is still a vertex to processDynamic.
            if x.status == Status::Expanding && x.scalar.is_none()
                || x.status == Status::Expanded
                    && x.extra.as_ref().is_some_and(|e| !e.structs.is_empty())
                    && self.cycle_waits.get(&w).is_some_and(|wait| {
                        wait.reads
                            .iter()
                            .any(|&(v, field)| v == w && field.is_some())
                    })
            {
                return Value::Vertex(w);
            }
        }
        if mode == ReadMode::ClosedArgument {
            let w = self.store.deref(w);
            let x = self.store.v(w);
            if x.status != Status::Expanding && x.err.as_ref().is_some_and(|e| e.is_incomplete()) {
                return Value::Vertex(w);
            }
        }
        if matches!(mode, ReadMode::Scalar | ReadMode::Concrete) && self.store.v(w).shared {
            // Go's evalStateCI finalizes a shared reference when scalarKnown
            // still leaves the target's cycle placeholder. A struct can
            // reach that state before processing its fields. A list already
            // has a marker, so only a concrete read needs its elements.
            let t = self.store.deref(w);
            let target = self.store.v(t);
            if target.status == Status::Expanded
                && (target.is_struct || (mode == ReadMode::Concrete && target.is_list))
            {
                self.stat_finalize_sharing(w);
                self.finalize(t);
            }
        }
        // Processing a reference can reveal a shared target that already
        // failed. Go's unifyNode checks for child errors after processRef,
        // without forcing pending fields of a partially evaluated target.
        if let Some(b) = self.operand_fault(w, mode) {
            return Value::Bottom(b);
        }
        let value = self.expanded_value(w);
        // A second resolution of an inline selector or index creates
        // a fresh, unevaluated vertex without the first read's source.
        if (mode == ReadMode::BottomCheck && matches!(value, Value::Top))
            || (mode == ReadMode::ErrorArgument
                && matches!(value, Value::Basic(_) | Value::Top | Value::Null))
        {
            return Value::Vertex(self.store.deref(w));
        }
        value
    }

    pub(crate) fn value_of(&mut self, w: VertexId) -> Value {
        self.expand(w);
        self.expanded_value(w)
    }

    fn expanded_value(&mut self, w: VertexId) -> Value {
        let w = self.store.deref(w);
        let x = self.store.v(w);
        if x.status == Status::Expanding {
            if x.scalar.is_some() && x.err.is_none() {
                return x.scalar.clone().unwrap_or(Value::Top);
            }
            // A closed list's elements are known before they are evaluated
            // (`a: [string]~(k,_): _Q[0:len(a[k])]`).
            if x.is_list
                && x.err.is_none()
                && x.extra.as_ref().is_some_and(|e| e.list_len.is_some())
            {
                return Value::Vertex(w);
            }
            self.blocked_reads.push((w, None));
            self.waits += 1;
            return Value::bottom(Bottom::new(crate::error::ErrCode::Cycle, IN_PROGRESS));
        }
        self.current_value(w)
    }

    pub(super) fn current_value(&self, w: VertexId) -> Value {
        let x = self.store.v(w);
        if let Some(e) = &x.err {
            return Value::Bottom(e.clone());
        }
        if x.is_disjunction || x.is_struct || x.is_list {
            return Value::Vertex(w);
        }
        if let Some(s) = &x.scalar {
            return s.clone();
        }
        if !x.constraints().is_empty() {
            return Value::Vertex(w);
        }
        if x.kind == Kind::TOP {
            return Value::Top;
        }
        Value::Basic(x.kind)
    }

    /// Resolves a value for use as an operand: vertices become their scalar, disjunctions their
    /// default. Structs and lists stay vertices.
    pub(crate) fn concrete(&mut self, v: &Value) -> Value {
        let Value::Vertex(w) = v else {
            return v.clone();
        };
        self.expand(*w);
        let w = self.store.deref(*w);
        let x = self.store.v(w);
        if let Some(e) = &x.err {
            return Value::Bottom(e.clone());
        }
        if x.is_disjunction {
            if let Some(d) = Disjunct::unique_default(x.disjuncts()).cloned() {
                if x.status == Status::Expanded {
                    self.finalize(w);
                }
                return self.concrete(&d);
            }
            return Value::Vertex(w);
        }
        if let Some(s) = &x.scalar
            && !x.is_struct
            && !x.is_list
        {
            return s.clone();
        }
        Value::Vertex(w)
    }

    /// Like Go's getDefault, report ambiguous alternatives at the operation
    /// that needs a single value, before checking its kind.
    pub(super) fn require_default(&mut self, value: &Value, pos: crate::ir::Pos) -> Value {
        let v = self.concrete(value);
        if let Value::Vertex(w) = v
            && self.store.v(w).is_disjunction
        {
            return Value::bottom(self.unresolved_disjunction(&v, pos));
        }
        v
    }

    /// The kind of a value.
    pub(crate) fn kind_of(&mut self, v: &Value) -> Kind {
        let Value::Vertex(w) = v else {
            return v.scalar_kind();
        };
        self.expand(*w);
        let w = self.store.deref(*w);
        let x = self.store.v(w);
        if x.err.is_some() {
            return Kind::BOTTOM;
        }
        if x.is_disjunction {
            let ds: Vec<Value> = x.disjuncts().iter().map(|d| d.value.clone()).collect();
            return ds.iter().fold(Kind::BOTTOM, |k, d| k | self.kind_of(d));
        }
        if let Some(s) = &x.scalar {
            return s.scalar_kind();
        }
        x.kind
    }

    /// Whether a value is concrete, recursively.
    pub(crate) fn is_concrete_deep(&mut self, v: &Value) -> bool {
        match self.concrete(v) {
            Value::Vertex(w) => {
                let w = self.store.deref(w);
                let x = self.store.v(w);
                if x.err.is_some() || x.is_disjunction {
                    return false;
                }
                if !(x.is_struct || x.is_list) {
                    return false;
                }
                let arcs = x.arcs.clone();
                arcs.into_iter().all(|a| {
                    let ax = self.store.v(a);
                    if ax.arc_type != ArcType::Member || !ax.label.is_data() {
                        return true;
                    }
                    self.is_concrete_deep(&Value::Vertex(a))
                })
            }
            c => c.is_concrete_scalar(),
        }
    }

    /// Regular fields of a struct value, in order.
    pub(crate) fn struct_fields(&mut self, v: &Value) -> Option<Vec<(Label, Value)>> {
        let Value::Vertex(w) = v else { return None };
        self.expand(*w);
        let w = self.store.deref(*w);
        if !self.store.v(w).is_struct {
            return None;
        }
        // In Go's field order, as `Value.Fields` iterates them; a required field is
        // there as the error that it is not present.
        let arcs = self.field_order(w);
        let mut out = Vec::with_capacity(arcs.len());
        for a in arcs {
            let (label, at) = {
                let ax = self.store.v(a);
                (ax.label, ax.arc_type)
            };
            if !label.is_regular() {
                continue;
            }
            match at {
                ArcType::Member => out.push((label, Value::Vertex(a))),
                ArcType::Required => {
                    let pos = self.conjunct_positions(a);
                    let b = crate::error::Bottom::incomplete("field is required but not present")
                        .at_all(&pos);
                    out.push((label, Value::Bottom(std::sync::Arc::new(b))));
                }
                _ => {}
            }
        }
        Some(out)
    }

    /// Go's `pkg.Struct.Len`: the number of regular fields of struct `v` that are not
    /// constraints (optional or required).
    pub(crate) fn struct_len(&mut self, v: &Value) -> Option<usize> {
        let Value::Vertex(w) = v else { return None };
        self.expand(*w);
        let w = self.store.deref(*w);
        if !self.store.v(w).is_struct {
            return None;
        }
        Some(
            self.store
                .v(w)
                .arcs
                .iter()
                .filter(|&&a| {
                    let ax = self.store.v(a);
                    ax.label.is_regular() && ax.arc_type == ArcType::Member
                })
                .count(),
        )
    }

    /// Go's `Vertex.ToDataAll`: `v` with only its regular fields and list elements,
    /// recursively, and no closedness; other values are kept as they are.
    pub(crate) fn data_all(&mut self, v: VertexId) -> Value {
        self.expand(v);
        let w = self.store.deref(v);
        let x = self.store.v(w);
        if x.err.is_some() || !(x.is_struct || x.is_list) {
            return Value::Vertex(v);
        }
        let is_list = x.is_list;
        let open = x.extra.as_ref().is_none_or(|e| e.list_len.is_none());
        let arcs = self.data_arcs(w);
        let size = if is_list {
            self.check_list_size(arcs.len())
        } else {
            self.check_struct_size(arcs.len())
        };
        if let Err(b) = size {
            return Value::Bottom(b);
        }
        if is_list {
            let elems: Vec<_> = arcs
                .into_iter()
                .map(|(_, a)| (self.data_all(a), Pos::NONE))
                .collect();
            return self.make_list(elems.into_iter(), open);
        }
        let elems: Vec<(Label, Value)> = arcs
            .into_iter()
            .map(|(l, a)| (l, self.data_all(a)))
            .collect();
        let x = self.store.new_vertex(Label::index(0), None);
        {
            let xm = self.store.vm(x);
            xm.is_struct = true;
            xm.kind = Kind::STRUCT;
            xm.arc_type = ArcType::Member;
        }
        for (l, e) in elems {
            let a = self.store.push_arc(x, l);
            if let Err(b) = self.fill_value(a, e, Pos::NONE) {
                return Value::Bottom(b);
            }
        }
        self.store.vm(x).status = Status::Expanded;
        Value::Vertex(x)
    }

    /// Builds a finished list value.
    pub(crate) fn make_list(
        &mut self,
        elems: impl ExactSizeIterator<Item = (Value, Pos)>,
        open: bool,
    ) -> Value {
        if let Err(b) = self.check_list_size(elems.len()) {
            return Value::Bottom(b);
        }
        let v = self.store.new_vertex(Label::index(0), None);
        {
            let x = self.store.vm(v);
            x.is_list = true;
            // Go's ListMarkerAt records openness at creation, before another file
            // can reference the result. Open data has no ellipsis or length limit.
            if !open {
                x.extra().list_len = Some(u32::try_from(elems.len()).unwrap_or(u32::MAX));
            }
            x.kind = Kind::LIST;
            x.arc_type = ArcType::Member;
        }
        for (i, (e, pos)) in elems.enumerate() {
            let a = self
                .store
                .push_arc(v, Label::index(u32::try_from(i).unwrap_or(u32::MAX)));
            if let Err(b) = self.fill_value(a, e, pos) {
                return Value::Bottom(b);
            }
        }
        self.store.vm(v).status = Status::Expanded;
        Value::Vertex(v)
    }

    /// Builds a finished struct value with regular fields.
    pub(crate) fn make_struct(&mut self, fields: Vec<(String, Value)>) -> Value {
        let v = self.store.new_vertex(Label::index(0), None);
        {
            let x = self.store.vm(v);
            x.is_struct = true;
            x.kind = Kind::STRUCT;
            x.arc_type = ArcType::Member;
        }
        for (k, e) in fields {
            let l = Label::string(&mut self.int, &k);
            let a = match self.store.arc(v, l) {
                Some(a) => a,
                None => {
                    if let Err(b) = self.check_struct_size(self.store.v(v).arcs.len() + 1) {
                        return Value::Bottom(b);
                    }
                    self.store.push_arc(v, l)
                }
            };
            if let Err(b) = self.fill_value(a, e, self.builtin_source) {
                return Value::Bottom(b);
            }
        }
        self.store.vm(v).status = Status::Expanded;
        Value::Vertex(v)
    }

    fn fill_value(&mut self, a: VertexId, e: Value, pos: Pos) -> Result<(), Arc<Bottom>> {
        self.check_host_limits()?;
        self.check_scalar_size(&e)?;
        let env = self.root_env();
        let x = self.store.vm(a);
        x.arc_type = ArcType::Member;
        // convert.fromGoValue gives newly converted scalar leaves the
        // call source. Existing CUE vertices keep their own conjuncts.
        let pos = if matches!(e, Value::Vertex(_)) {
            Pos::NONE
        } else {
            pos
        };
        x.conjuncts.push(Conjunct {
            expr: ConjExpr::Value(e, pos),
            env,
            close: CloseCtx::default(),
        });
        Ok(())
    }

    /// A disjunction value without defaults.
    pub(crate) fn make_disjunction(&mut self, vals: Vec<Value>) -> Value {
        self.make_marked_disjunction(vals.into_iter().map(|v| (v, false)).collect())
    }

    /// A disjunction whose terms may be marked as defaults (`*null | _`).
    pub(crate) fn make_marked_disjunction(&mut self, vals: Vec<(Value, bool)>) -> Value {
        let has_defaults = vals.iter().any(|(_, m)| *m);
        let v = self.store.new_vertex(Label::index(0), None);
        {
            let x = self.store.vm(v);
            x.arc_type = ArcType::Member;
            x.is_disjunction = true;
            x.extra().disjuncts = vals
                .into_iter()
                .map(|(value, marked)| Disjunct {
                    value,
                    mode: DefaultMode::of_term(has_defaults, marked),
                })
                .collect();
        }
        self.store.vm(v).status = Status::Expanded;
        Value::Vertex(v)
    }

    /// The literal `e` in `env`, closed (`close({...})`, `__closeAll({...})`).
    pub(crate) fn close_expr(&mut self, e: ExprId, env: EnvId, recursive: bool) -> Value {
        let g = self.groups.fresh(recursive);
        let t = self.store.new_vertex(Label::index(0), None);
        let tx = self.store.vm(t);
        tx.arc_type = ArcType::Member;
        tx.conjuncts.push(Conjunct {
            expr: ConjExpr::Expr(e),
            env,
            close: CloseCtx {
                group: g,
                from_def: recursive,
                ..CloseCtx::default()
            },
        });
        self.ensure_groups(t, g);
        self.stat_inline(t);
        self.schedule_arc(t);
        Value::Vertex(t)
    }

    /// `close(v)`: the value with a non-recursive closedness group.
    pub(crate) fn close_value(&mut self, v: &Value, recursive: bool) -> Value {
        let Value::Vertex(w) = v else {
            return v.clone();
        };
        // Go calls close once per alternative. A computed disjunction has
        // no source conjuncts to replay. Keep the choice on the call itself
        // so that rebuilding an embedding does not create another choice.
        let node = self.store.v(*w);
        if node.is_disjunction && node.conjuncts.is_empty() {
            let terms = node.disjuncts().to_vec();
            let closed = terms
                .into_iter()
                .map(|d| {
                    let kind = self.term_kind(&d.value);
                    if kind != Kind::BOTTOM && !kind.overlaps(Kind::STRUCT | Kind::LIST) {
                        return (d.value, d.mode == DefaultMode::Is);
                    }
                    // Go's share initializes detached elements to record
                    // their prospective parent. Rooted elements remain lazy.
                    if let Value::Vertex(a) = d.value
                        && self.store.v(a).in_temp
                    {
                        self.schedule_arc(a);
                    }
                    let v = crate::engine::grow_stack(|| self.close_value(&d.value, recursive));
                    (v, d.mode == DefaultMode::Is)
                })
                .collect();
            return self.make_marked_disjunction(closed);
        }
        let g = self.groups.fresh(recursive);
        let t = self.store.new_vertex(Label::index(0), None);
        let env = self.root_env();
        let conjuncts = self.store.v(*w).conjuncts.clone();
        let tx = self.store.vm(t);
        tx.arc_type = ArcType::Member;
        if conjuncts.is_empty() {
            tx.conjuncts.push(Conjunct {
                expr: ConjExpr::value(Value::Vertex(*w)),
                env,
                close: CloseCtx {
                    group: g,
                    from_def: recursive,
                    ..CloseCtx::default()
                },
            });
        } else {
            let cs: Vec<Conjunct> = conjuncts
                .into_iter()
                .map(|c| Conjunct {
                    close: CloseCtx {
                        group: self.groups.nest(c.close.group, g),
                        from_def: recursive || c.close.from_def,
                        ..c.close
                    },
                    ..c
                })
                .collect();
            self.store.vm(t).conjuncts = cs;
        }
        // Go's Wrap initializes the inline wrapper before the caller
        // schedules its conjuncts with the new closing requirement.
        self.ensure_groups(t, g);
        self.stat_inline(t);
        self.schedule_arc(t);
        Value::Vertex(t)
    }

    /// `xe` is the operand expression and `e` the unary expression (Go's `x.X` and `x`).
    fn unary(&mut self, op: UnOp, x: &Value, xe: ExprId, e: ExprId) -> Value {
        let c = self.require_default(x, self.prog.pos(e));
        match (op, &c) {
            (_, Value::Bottom(_)) => c,
            (UnOp::Neg, Value::Num(n)) => Value::Num(n.neg()),
            (UnOp::Pos, Value::Num(..)) => c,
            (UnOp::Not, Value::Bool(b)) => Value::Bool(!b),
            _ => {
                let tok = match op {
                    UnOp::Neg => "-",
                    UnOp::Pos => "+",
                    UnOp::Not => "!",
                };
                let k = self.argument_kind(&c, ArgumentForm::Value);
                let want = if op == UnOp::Not {
                    Kind::BOOL
                } else {
                    Kind::NUMBER
                };
                // Go's UnaryExpr.evaluate.
                if k.overlaps(want) {
                    let s = self.fmt_expr(xe);
                    Value::bottom(
                        Bottom::incomplete(format!(
                            "operand {s} of '{tok}' not concrete (was {})",
                            k.name()
                        ))
                        .at(self.prog.pos(xe))
                        .primary_if_placed(),
                    )
                } else {
                    let s = self.fmt_expr(e);
                    // Go's `NewErrf` at the expression (`c.pos()`).
                    Value::bottom(
                        Bottom::eval(format!("invalid operation {s} ({tok} {})", k.name()))
                            .at(self.prog.pos(e))
                            .primary(),
                    )
                }
            }
        }
    }

    /// A bound `op x` (Go's `BoundExpr.evaluate`): ordered bounds take numbers, strings and
    /// bytes; `==` and `!=` also null, bools, lists and structs.
    fn bound_expr(
        &mut self,
        op: crate::ir::BoundOp,
        x: ExprId,
        env: EnvId,
        pos: crate::ir::Pos,
    ) -> Value {
        use crate::ir::BoundOp;
        let mut source = None;
        let xv = self.eval_with_source(x, env, ReadMode::Scalar, &mut source);
        let c = self.concrete(&xv);
        if let Value::Bottom(_) = c {
            return c;
        }
        if let Value::Vertex(w) = c
            && self.store.v(w).is_disjunction
        {
            let k = self.kind_of(&c);
            let d = self.fmt_value(&c);
            return Value::bottom(Bottom::incomplete(format!(
                "unresolved disjunction {d} (type {})",
                k.name()
            )));
        }
        let at = self.prog.pos(x);
        let k = self.kind_of(&c);
        let eq = matches!(op, BoundOp::Eq | BoundOp::Ne);
        let ordered = [
            Kind::INT,
            Kind::FLOAT,
            Kind::NUMBER,
            Kind::STRING,
            Kind::BYTES,
        ];
        let unordered = [Kind::NULL, Kind::STRUCT, Kind::LIST, Kind::BOOL];
        let non_concrete = |this: &mut Self| {
            let s = this.fmt_expr(x);
            Value::bottom(
                Bottom::incomplete(format!("non-concrete value {s} for bound {}", op.token()))
                    .at(at),
            )
        };
        if unordered.contains(&k) {
            if !eq {
                let msg = format!("cannot use {} for bound {}", k.name(), op.token());
                return Value::bottom(Bottom::eval(msg).at(at).primary_if_placed());
            }
        } else if !ordered.contains(&k) {
            let mut mask = Kind::NUMBER | Kind::STRING | Kind::BYTES;
            if eq {
                mask = mask | Kind::NULL | Kind::STRUCT | Kind::LIST | Kind::BOOL;
            }
            if k.overlaps(mask) {
                return non_concrete(self);
            }
            let msg = format!(
                "invalid value {} (type {}) for bound {}",
                self.fmt_value(&c),
                k.name(),
                op.token()
            );
            return Value::bottom(Bottom::eval(msg).at(at).primary_if_placed());
        }
        // A struct or list is concrete as a bound value; a scalar must be.
        let concrete = k.leq(Kind::STRUCT | Kind::LIST) || c.is_concrete_scalar();
        if !concrete {
            if matches!(
                self.prog.ir(x),
                Ir::Top
                    | Ir::Basic(_)
                    | Ir::Null
                    | Ir::Bool(_)
                    | Ir::Num(_)
                    | Ir::Str(_)
                    | Ir::Bytes(_)
            ) {
                return Value::bottom(
                    Bottom::eval("bound has fixed non-concrete value")
                        .at(pos)
                        .primary_if_placed(),
                );
            }
            return non_concrete(self);
        }
        let operand_pos = source
            .map(|v| self.store.v(self.store.deref(v)).scalar_pos)
            .filter(|pos| !pos.is_none())
            .unwrap_or(at);
        Value::Bound(op, Arc::new(c), operand_pos)
    }

    /// The non-interpolated form of Go's `errorBuiltin` uses `ToString` on its
    /// argument. Failed conversions add their error to the empty user message.
    pub(crate) fn error_value(
        &mut self,
        value: &Value,
        site: crate::ir::Pos,
        arg: crate::ir::Pos,
        form: ArgumentForm,
    ) -> Value {
        use crate::error::{ErrCode, combine};
        let user = |msg| {
            Bottom::new(ErrCode::User, msg)
                .at(site)
                .primary_if_placed()
                .arc()
        };
        let value = if form == ArgumentForm::Value {
            self.concrete(value)
        } else {
            value.clone()
        };
        let want = Kind::STRING | Kind::NUMBER | Kind::BYTES | Kind::BOOL;
        if site.is_none() {
            return Value::Bottom(user(String::new()));
        }
        if let Value::Bottom(b) = value {
            return Value::Bottom(combine(b, user(String::new())));
        }
        let out = scalar_text(&value, false);
        if out.is_none() {
            let kind = self.argument_kind(&value, form);
            if !kind.overlaps(want) {
                let err = Bottom::eval(format!(
                    "cannot use {} (type {}) as type {}",
                    self.fmt_argument(&value, form),
                    kind.name(),
                    want.name()
                ))
                .at(site)
                .primary_if_placed();
                let err = match value {
                    Value::Vertex(w)
                        if form != ArgumentForm::Value || self.store.v(w).is_disjunction =>
                    {
                        err
                    }
                    Value::Vertex(w) => err.at_all(&self.node_positions(w)),
                    _ => err.at(arg),
                };
                return Value::Bottom(combine(err.arc(), user(String::new())));
            }
        }
        Value::Bottom(user(
            String::from_utf8_lossy(&out.unwrap_or_default()).into_owned(),
        ))
    }

    pub(super) fn argument_form(&self, called: Option<CallOrigin>, value: &Value) -> ArgumentForm {
        let Some(call) = called else {
            return ArgumentForm::Value;
        };
        if self.registry.lookup("", "and") == Some(call.func)
            && (matches!(value, Value::Top)
                || matches!(value, Value::Vertex(w) if self.store.v(*w).status == Status::Unprocessed))
        {
            return ArgumentForm::Conjunction;
        }
        let Value::Vertex(w) = value else {
            return ArgumentForm::Value;
        };
        let node = self.store.v(*w);
        if self.registry.lookup("", "close") == Some(call.func)
            && self.wrapped_disjunction(*w).is_some()
        {
            return ArgumentForm::Disjunction;
        }
        if self.registry.lookup("", "or") == Some(call.func) {
            if node.is_disjunction && node.parent.is_none() {
                return ArgumentForm::Disjunction;
            }
            if node.status == Status::Unprocessed {
                return ArgumentForm::Element;
            }
        }
        ArgumentForm::Value
    }

    // A finalized list element can itself be a disjunction. Its alternatives
    // carry the kinds, while the enclosing vertex can still have kind top.
    // Do not call kind_of here, as it would expand pending elements.
    fn term_kind(&self, value: &Value) -> Kind {
        let Value::Vertex(w) = value else {
            return value.scalar_kind();
        };
        let node = self.store.v(self.store.deref(*w));
        if node.is_disjunction {
            node.disjuncts()
                .iter()
                .fold(Kind::BOTTOM, |k, d| k | self.term_kind(&d.value))
        } else {
            node.kind
        }
    }

    /// The kind of a conjunction or disjunction is computed from its terms
    /// as they stand. Reading it must not evaluate pending list elements.
    pub(crate) fn argument_kind(&mut self, value: &Value, form: ArgumentForm) -> Kind {
        let Value::Vertex(w) = value else {
            // A standalone validator has the kind of its first parameter.
            return self.constraint_kind(value);
        };
        let node = self.store.v(*w);
        match form {
            ArgumentForm::Value => self.kind_of(value),
            ArgumentForm::Element => node.kind,
            ArgumentForm::Disjunction => {
                self.term_kind(&Value::Vertex(self.wrapped_disjunction(*w).unwrap_or(*w)))
            }
            ArgumentForm::Conjunction => {
                node.conjuncts.iter().fold(Kind::TOP, |k, c| match &c.expr {
                    ConjExpr::Value(v, _) => k & self.term_kind(v),
                    ConjExpr::Expr(_) => k,
                })
            }
        }
    }

    pub(crate) fn fmt_argument(&mut self, value: &Value, form: ArgumentForm) -> String {
        if let Value::Vertex(w) = value
            && form != ArgumentForm::Value
        {
            return self.fmt_terms(*w);
        }
        self.fmt_value(value)
    }

    fn error_argument(
        &mut self,
        x: ExprId,
        env: EnvId,
        v: Value,
        inputs: &mut Vec<crate::ir::Pos>,
        called: Option<CallOrigin>,
        source: Option<VertexId>,
    ) -> MessageArg {
        // EvaluateKeepState returns and/or as an unevaluated conjunction
        // or disjunction. Expanding it here would simplify or reject terms
        // and give the result the source positions of its elements.
        let callee = called.map(|origin| origin.func);
        match (self.argument_form(called, &v), &v) {
            (ArgumentForm::Conjunction, Value::Top) => {
                return MessageArg::Node("_".into(), MessageNode::Expression(x, "*adt.Top"));
            }
            (ArgumentForm::Conjunction | ArgumentForm::Disjunction, Value::Vertex(w)) => {
                return MessageArg::Terms(*w);
            }
            (ArgumentForm::Element, _) => return MessageArg::Scalar(Vec::new()),
            _ => {}
        }
        let closing = callee.is_some() && callee == self.registry.lookup("", "close");
        if let Value::Vertex(w) = v
            && self.store.v(w).has_deferred_tasks()
        {
            inputs.extend(self.node_positions(w));
            return MessageArg::Vertex(self.message_value(w));
        }
        let (c, origin) = if let Value::Vertex(w) = v {
            self.expand(w);
            // Go's evalStateCI returns a finalized child error instead of
            // the shared vertex. errorBuiltin then prints the expression.
            if let Some(b) = self.finalized_fault(w) {
                (Value::Bottom(b), None)
            } else {
                (self.current_value(self.store.deref(w)), Some(w))
            }
        } else {
            (v, None)
        };
        if let Some(scalar) = scalar_text(&c, false) {
            return MessageArg::Scalar(scalar.into_owned());
        }
        match c {
            Value::Bottom(err) => {
                // evalStateCI preserves vertices with incomplete errors.
                // A closed argument retains the source of the wrapped value.
                if err.is_incomplete()
                    && let Some(w) = origin
                    && self.closed_literal(x).is_none()
                    && !(closing
                        && called
                            .is_some_and(|call| matches!(self.prog.ir(call.expr), Ir::List { .. })))
                {
                    let target = self
                        .store
                        .v(w)
                        .extra
                        .as_ref()
                        .and_then(|e| e.wrapped)
                        .unwrap_or(w);
                    let target = self.store.deref(target);
                    inputs.extend(self.node_positions(if closing { target } else { w }));
                    let mut path = String::new();
                    if (closing || self.store.v(w).shared)
                        && self.print_shared_path(&mut path, target, target)
                    {
                        return MessageArg::Node(path, MessageNode::Vertex(w));
                    }
                    return MessageArg::Vertex(target);
                }
                inputs.push(self.prog.pos(x));
                let kind = error_expr_type(self.prog.ir(x));
                MessageArg::Node(self.fmt_expr(x), MessageNode::Expression(x, kind))
            }
            Value::Vertex(w) => {
                // A close call distributes over alternatives. The resulting
                // disjunction itself has no source conjuncts.
                if closing
                    && let Some(source) = self.store.v(w).extra.as_ref().and_then(|e| e.wrapped)
                {
                    let node = self.store.v(w);
                    if !node.is_struct && !node.is_list && !node.is_disjunction {
                        // Closing a scalar constraint returns the value itself,
                        // without the wrapper's conjuncts or a shared path.
                        inputs.extend(self.value_pos(w));
                        return self.message_base(source);
                    }
                    if !node.is_disjunction {
                        inputs.extend(self.node_positions(w));
                    }
                    MessageArg::Node(self.fmt_wrapped(w, source), MessageNode::Vertex(w))
                } else {
                    let arg = origin.unwrap_or(w);
                    inputs.extend(self.node_positions(arg));
                    // A shared inline conjunction prints its target by path,
                    // just like a shared close argument.
                    if self.store.v(arg).shared
                        && (self.store.v(w).is_struct || self.store.v(w).is_list)
                    {
                        return MessageArg::Node(
                            self.fmt_wrapped(arg, w),
                            MessageNode::Vertex(arg),
                        );
                    }
                    if !self.store.v(w).constraints().is_empty() {
                        inputs.extend(self.value_pos(w));
                    }
                    if let Some(&name) = self.prog.ranges.get(&x) {
                        return MessageArg::Node(
                            name.into(),
                            MessageNode::Expression(x, "*adt.Conjunction"),
                        );
                    }
                    MessageArg::Vertex(self.message_value(w))
                }
            }
            _ => {
                // Builtins have no source. Closing a non-composite returns
                // the original node, including its position.
                if origin.is_some() || !matches!(c, Value::Func(..)) {
                    let arg = called.map_or(x, |origin| origin.expr);
                    if let Some(w) = origin {
                        // NewPosf keeps a reference's conjuncts even when its
                        // value has no source of its own, as for top.
                        inputs.extend(self.node_positions(w));
                        inputs.extend(self.value_pos(self.store.deref(w)));
                    } else if closing && let Some(w) = source {
                        inputs.extend(self.value_pos(self.store.deref(w)));
                        if matches!(c, Value::Top | Value::Basic(_) | Value::Null) {
                            return self.message_base(w);
                        }
                    } else {
                        inputs.extend(self.arg_pos(&c, Some((arg, env))));
                    }
                }
                let reference = origin.or(source).filter(|_| callee.is_none());
                let node = message_node(x, reference, &c);
                MessageArg::Node(self.fmt_value(&c), node)
            }
        }
    }

    pub(super) fn interpolate(
        &mut self,
        e: ExprId,
        env: EnvId,
        error_site: Option<crate::ir::Pos>,
    ) -> Value {
        let Ir::Interpolation {
            parts,
            exprs,
            bytes,
        } = self.prog.ir(e).clone()
        else {
            return Value::Top;
        };
        let mut out: Vec<u8> = Vec::new();
        let mut inputs = Vec::new();
        let mut args = Vec::new();
        // Like Go's Interpolation.evaluate, every part is evaluated and the errors combine.
        // Once an error is recorded, Go's evalState yields it for later parts, so those are
        // not converted: only their own evaluation errors are added.
        let mut err: Option<Arc<Bottom>> = None;
        for (i, p) in parts.iter().enumerate() {
            if error_site.is_none()
                && let Err(b) = self.check_string_size(out.len().saturating_add(p.len()))
            {
                return Value::Bottom(b);
            }
            out.extend_from_slice(p.as_bytes());
            let Some(&x) = exprs.get(i) else { break };
            // An inline unification is kept as its vertex, whose value is reported where it
            // is written (Go's `Pos(v)` of the `BasicType` its `kindExpr` gave).
            let mut callee = None;
            let mut source = None;
            let inline = match self.prog.ir(x) {
                Ir::Unify(..) | Ir::Disjunction { .. } | Ir::Open(_) => true,
                Ir::List { .. } | Ir::Struct(_) => error_site.is_some(),
                _ => false,
            };
            let mut recorded = false;
            let (v, inline) = if inline {
                match self.temp_inline(x, env, self.prog.pos(x)) {
                    // NewPosf collects both the value source and the inline
                    // conjunct. Keep the vertex until error_argument reads it.
                    Ok(t) if error_site.is_some() => (Value::Vertex(t), Some(t)),
                    Ok(t) => (self.value_of(t), Some(t)),
                    Err(b) => (b, None),
                }
            } else {
                let mode = if error_site.is_some() {
                    ReadMode::ErrorArgument
                } else {
                    ReadMode::Scalar
                };
                let v = crate::engine::grow_stack(|| {
                    self.eval_traced(x, env, mode, &mut callee, &mut source, &mut recorded)
                });
                (v, None)
            };
            if error_site.is_some() {
                // errorBuiltin uses EvaluateKeepState, not the default that
                // ordinary string interpolation selects from a disjunction.
                out.extend_from_slice(b"%v");
                args.push(self.error_argument(x, env, v, &mut inputs, callee, source));
                continue;
            }
            let c = self.concrete(&v);
            if err.is_some() && !matches!(c, Value::Bottom(_)) {
                continue;
            }
            let text = if matches!(c, Value::Null) {
                Some(Cow::Borrowed(b"null".as_slice()))
            } else {
                scalar_text(&c, bytes)
            };
            if let Some(text) = text {
                if let Err(b) = self.check_string_size(out.len().saturating_add(text.len())) {
                    return Value::Bottom(b);
                }
                out.extend_from_slice(&text);
                continue;
            }
            let b = match c {
                Value::Bottom(b) if inline.is_some() && b.pos.is_empty() => {
                    (*b).clone().at(self.prog.pos(x)).arc()
                }
                Value::Bottom(b) => b,
                other => {
                    let s = self.fmt_value(&other);
                    let pos = self.prog.pos(x);
                    let k = self.kind_of(&other);
                    let want = Kind::STRING | Kind::NUMBER | Kind::BYTES | Kind::BOOL;
                    // Go's toStringValue: a value of another kind is a type error
                    // (`cannot use %s (type %s) as type %s`), concrete or not.
                    if k.meet(want).is_bottom() {
                        let error = Bottom::eval(format!(
                            "cannot use {s} (type {}) as type {}",
                            k.name(),
                            want.name()
                        ));
                        // Go's typeError passes the unwrapped value to NewPosf,
                        // which includes every leaf conjunct of a vertex.
                        match other {
                            Value::Vertex(w) => error.at_all(&self.node_positions(w)),
                            _ => error.at(pos),
                        }
                        .arc()
                    } else {
                        // Go: `NewPosf(c.pos(), ..., v)` with `v` the part's value
                        // (`Unwrap`ped), at its own source.
                        let w = match v {
                            Value::Vertex(w) => Some(w),
                            _ => inline.or_else(|| self.resolve(x, env).ok().flatten()),
                        };
                        let decl = match w {
                            Some(w) => self.value_pos(self.store.deref(w)),
                            None => vec![pos],
                        };
                        Bottom::incomplete(format!("non-concrete value {s} (type {})", k.name()))
                            .at_all(&decl)
                            .arc()
                    }
                }
            };
            // evalStateCI restores the saved errors after errors recorded
            // while evaluating the part, then appends any returned bottom.
            err = Some(match err {
                Some(a) if recorded => crate::error::combine(b, a),
                Some(a) => crate::error::combine(a, b),
                None => b,
            });
        }
        if let Some(pos) = error_site {
            let msg = Message {
                start: 0,
                format: out,
                args,
            };
            let mut b = Bottom::new(crate::error::ErrCode::User, self.format_message(&msg))
                .at(pos)
                .primary_if_placed()
                .at_all(&inputs);
            if msg.args.iter().any(|a| !matches!(a, MessageArg::Scalar(_))) {
                b.deferred().message = Some(msg);
            }
            return Value::bottom(b);
        }
        // Go wraps the error: `errors.Wrapf(err, Pos(x), "invalid interpolation")`.
        if let Some(b) = err {
            return Value::bottom(b.wrapped_at("invalid interpolation", self.prog.pos(e)));
        }
        if bytes {
            Value::Bytes(Arc::from(out))
        } else {
            // Every piece is valid UTF-8 by now.
            let s = String::from_utf8(out)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
            Value::Str(Arc::from(s))
        }
    }
}

fn message_node(expr: ExprId, reference: Option<VertexId>, value: &Value) -> MessageNode {
    if let Some(w) = reference {
        return MessageNode::Vertex(w);
    }
    let kind = match value {
        Value::Func(id, _) => return MessageNode::Builtin(*id),
        Value::Top => "*adt.Top",
        Value::Null => "*adt.Null",
        Value::Basic(_) => "*adt.BasicType",
        Value::Bound(..) => "*adt.BoundValue",
        Value::Validator(_) => "*adt.BuiltinValidator",
        Value::Fn(_) => "*adt.FuncValue",
        _ => unreachable!("concrete scalars and vertices handled by error_argument"),
    };
    MessageNode::Expression(expr, kind)
}

// A failed interpolation argument retains its expression, not its result.
fn error_expr_type(expr: &Ir) -> &'static str {
    match expr {
        Ir::Binary { .. } | Ir::Unify(..) => "*adt.BinaryExpr",
        Ir::Unary { .. } => "*adt.UnaryExpr",
        Ir::Bound { .. } => "*adt.BoundExpr",
        Ir::Disjunction { .. } => "*adt.DisjunctionExpr",
        Ir::Call { .. } => "*adt.CallExpr",
        Ir::FieldRef { .. } => "*adt.FieldReference",
        Ir::LetRef { .. } => "*adt.LetReference",
        Ir::ValueRef {
            field_alias: true, ..
        } => "*adt.DynamicReference",
        Ir::ValueRef { .. } => "*adt.ValueReference",
        Ir::LabelRef { .. } => "*adt.LabelReference",
        Ir::Import(_) => "*adt.ImportReference",
        Ir::Selector { .. } => "*adt.SelectorExpr",
        Ir::Index { .. } => "*adt.IndexExpr",
        Ir::Slice { .. } => "*adt.SliceExpr",
        Ir::Interpolation { .. } => "*adt.Interpolation",
        Ir::Struct(_) => "*adt.StructLit",
        Ir::List { .. } => "*adt.ListLit",
        Ir::Open(_) => "*adt.OpenExpr",
        _ => "*adt.Bottom",
    }
}

/// Go's `ToString` accepts four scalar kinds. Byte interpolation also
/// preserves byte sequences that are invalid in strings.
fn scalar_text(value: &Value, bytes: bool) -> Option<Cow<'_, [u8]>> {
    Some(match value {
        Value::Str(s) => Cow::Borrowed(s.as_bytes()),
        Value::Bytes(b) if bytes || std::str::from_utf8(b).is_ok() => Cow::Borrowed(b),
        Value::Bytes(b) => {
            let mut out = Vec::new();
            push_valid_utf8(&mut out, b);
            Cow::Owned(out)
        }
        Value::Num(n) => Cow::Owned(n.to_json().into_bytes()),
        Value::Bool(b) => Cow::Borrowed(if *b { b"true" } else { b"false" }),
        _ => return None,
    })
}

/// Appends `b` with every run of invalid UTF-8 replaced by one U+FFFD (Go's
/// `strings.ToValidUTF8`).
fn push_valid_utf8(out: &mut Vec<u8>, b: &[u8]) {
    let mut in_run = false;
    for c in b.utf8_chunks() {
        if !c.valid().is_empty() {
            out.extend_from_slice(c.valid().as_bytes());
            in_run = false;
        }
        if !c.invalid().is_empty() && !in_run {
            out.extend_from_slice("\u{FFFD}".as_bytes());
            in_run = true;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn invalid_runs_become_one_replacement() {
        let mut out = Vec::new();
        super::push_valid_utf8(&mut out, b"a\x80\x95a\xed\x95b");
        assert_eq!(String::from_utf8(out).unwrap(), "a\u{FFFD}a\u{FFFD}b");
    }
}
