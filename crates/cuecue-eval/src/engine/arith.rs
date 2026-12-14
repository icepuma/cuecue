//! Binary operators, equality and slicing.

use std::cmp::Ordering;
use std::sync::Arc;

use super::expr::ReadMode;
use crate::builtin::ArgumentForm;
use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::ir::{ArcType, BinOp, ExprId, Pos};
use crate::kind::Kind;
use crate::label::Label;
use crate::store::{EnvId, PostCheck, Status, VertexId};
use crate::value::Value;

impl Engine {
    pub(crate) fn binary(
        &mut self,
        op: BinOp,
        x: ExprId,
        y: ExprId,
        env: EnvId,
        pos: Pos,
    ) -> Value {
        for e in [x, y] {
            if let Some(b) = self.concrete_impossible(op.token(), e) {
                return b;
            }
        }
        // `x == _|_` / `x != _|_`: whether `x` is an error (an existence test).
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let is_bot = |e: ExprId| matches!(self.prog.ir(e), crate::ir::Ir::Bottom(_));
            // Go tests the right operand if the left is the literal, also if both are.
            let other = match (is_bot(x), is_bot(y)) {
                (true, _) => Some(y),
                (false, true) => Some(x),
                _ => None,
            };
            if let Some(o) = other {
                // Go's PushState supplies the comparison site to field checks.
                let saved = std::mem::replace(&mut self.validator_src, pos);
                let outer = std::mem::replace(&mut self.in_bottom_check, true);
                let result = self.compare_bottom(o, env, op);
                self.in_bottom_check = outer;
                self.validator_src = saved;
                return result;
            }
        }
        let mut sources = [None; 2];
        let xv = self.eval_with_source(x, env, ReadMode::Concrete, &mut sources[0]);
        // Short-circuit logical operators (`@experiment(shortcircuit)`).
        if matches!(op, BinOp::And | BinOp::Or)
            && self.prog.short_circuit.contains(&self.prog.pos(x).file)
        {
            let xc = self.concrete(&xv);
            match (&xc, op) {
                (Value::Bool(false), BinOp::And) => return Value::Bool(false),
                (Value::Bool(true), BinOp::Or) => return Value::Bool(true),
                _ => {}
            }
        }
        let yv = self.eval_with_source(y, env, ReadMode::Concrete, &mut sources[1]);
        self.binop(op, &xv, &yv, ([x, y], sources, pos))
    }

    /// Go's OpContext.validate checks scalar concreteness, but a composite
    /// fails only if it contains a permanent error. An unresolved disjunction
    /// has no default to test and keeps the initial non-error result.
    fn compare_bottom(&mut self, expr: ExprId, env: EnvId, op: BinOp) -> Value {
        let mut called = None;
        let value = self.eval_argument(expr, env, ReadMode::BottomCheck, &mut called, &mut None);
        let form = self.argument_form(called, &value);
        // Go's validate operates on the value returned by the call. A
        // conjunction is still a constraint here, even if its terms would
        // unify to a concrete scalar. A missing base value unwraps to nil.
        if form == ArgumentForm::Element {
            return Value::Bool(op == BinOp::Ne);
        }
        let raw_constraint =
            form == ArgumentForm::Conjunction || called.is_some() && matches!(value, Value::Top);
        let resolved = if raw_constraint {
            if self.argument_kind(&value, form).overlaps(Kind::COMPOSITE) {
                // A composite that has no vertex to finalize cannot
                // resolve at this stage. Report the permanent cycle.
                return Value::bottom(crate::error::CYCLE_PLACEHOLDER.as_ref().clone());
            }
            value.clone()
        } else {
            self.concrete(&value)
        };
        let failed = match &resolved {
            Value::Bottom(b) if b.code == ErrCode::Cycle => return resolved,
            Value::Bottom(b) => {
                if b.code == ErrCode::Incomplete {
                    crate::engine::grow_stack(|| self.eval_expr_inner(expr, env, ReadMode::Ignore));
                    self.defer_comparison(expr, env, true);
                }
                true
            }
            Value::Vertex(w) if self.store.v(*w).is_disjunction => false,
            _ if !raw_constraint && self.kind_of(&resolved).overlaps(Kind::COMPOSITE) => {
                if let Value::Vertex(w) = value {
                    // A recursive check of an ancestor is a depth cycle.
                    if self.store.v(self.store.deref(w)).status == Status::Finalizing {
                        self.defer_comparison(expr, env, true);
                        true
                    } else {
                        self.finalize(w);
                        self.check_pending_children(env, w, self.prog.pos(expr));
                        self.fault(w).is_some_and(|(_, err)| !err.is_incomplete())
                    }
                } else {
                    false
                }
            }
            _ => {
                self.defer_comparison(expr, env, false);
                // Go's validate reads the operand again in yield mode after
                // recording the non-monotonic check.
                self.eval_expr(expr, env);
                !resolved.is_concrete_scalar()
            }
        };
        Value::Bool(failed == (op == BinOp::Eq))
    }

    fn replay_comparison(&mut self, expr: ExprId, env: EnvId) -> bool {
        let mut called = None;
        let value = self.eval_argument(expr, env, ReadMode::Ignore, &mut called, &mut None);
        // Rechecking for an error must not unify a raw conjunction either.
        if self.argument_form(called, &value) != ArgumentForm::Value {
            return false;
        }
        match self.concrete(&value) {
            Value::Bottom(_) => true,
            Value::Vertex(w) => self.finalized_fault(w).is_some(),
            _ => false,
        }
    }

    /// Go's `verifyNonMonotonicResult`.
    fn defer_comparison(&mut self, expr: ExprId, env: EnvId, expect_error: bool) {
        let v = self.store.deref(self.store.env(env).vertex);
        if self.store.v(v).status == Status::Final {
            return;
        }
        self.store
            .vm(v)
            .checks_mut()
            .post_checks
            .push(PostCheck::Comparison {
                env,
                expr,
                expect_error,
                cycle_refs: self.cycle_refs,
                chain: self.copying.clone(),
            });
    }

    /// Check error status after the fields are complete. A constraint
    /// becoming concrete is valid even if it originally matched `_|_`.
    pub(super) fn run_post_checks(&mut self, v: VertexId) {
        let Some(checks) = self
            .store
            .vm(v)
            .extra
            .as_mut()
            .and_then(|e| e.checks.as_mut())
        else {
            return;
        };
        for check in std::mem::take(&mut checks.post_checks) {
            let (env, expr, expect_error, cycle_refs, chain) = match check {
                PostCheck::Frozen { path, error } => {
                    if let Some(w) = path
                        .into_iter()
                        .try_fold(v, |w, l| self.store.arc(self.store.deref(w), l))
                    {
                        self.store.vm(w).extra().failed_cycle = true;
                        self.add_err(w, error);
                    }
                    continue;
                }
                PostCheck::Comparison {
                    env,
                    expr,
                    expect_error,
                    cycle_refs,
                    chain,
                } => (env, expr, expect_error, cycle_refs, chain),
            };
            let cycle_refs = std::mem::replace(&mut self.cycle_refs, cycle_refs);
            let chain = std::mem::replace(&mut self.copying, chain);
            let failed = self.replay_comparison(expr, env);
            self.copying = chain;
            self.cycle_refs = cycle_refs;
            if failed != expect_error {
                let msg = format!(
                    "circular dependency in evaluation of conditionals: {} changed after evaluation",
                    self.fmt_expr(expr)
                );
                let err = Bottom::new(ErrCode::Cycle, msg)
                    .at(self.prog.pos(expr))
                    .primary_if_placed();
                // A failed post-check is a real cycle error, not the
                // temporary cycle marker used while resolving a reference.
                self.store.vm(v).extra().failed_cycle = true;
                self.add_err(v, err.arc());
            }
        }
    }

    fn repetition(
        &mut self,
        n: &crate::num::Num,
        what: &str,
        width: usize,
    ) -> Result<usize, Arc<Bottom>> {
        let k = repeat_count(n, what).map_err(Bottom::arc)?;
        self.check_string_size(width.saturating_mul(k))?;
        Ok(k)
    }

    /// Identify the scalar read that produced an operand's frozen
    /// cycle. A nested expression can propagate the same failure.
    fn frozen_operand(&self, b: &Arc<Bottom>) -> Option<VertexId> {
        if !b.deferred.as_ref()?.concrete_cycle {
            return None;
        }
        self.parked
            .last()?
            .operand_waits
            .iter()
            .find_map(|&(w, _, _)| {
                let cycle = self.store.v(w).extra.as_ref()?.frozen_cycle.as_ref()?;
                Arc::ptr_eq(b, cycle).then_some(w)
            })
    }

    /// Retain the vertices read by the operands. Resolving a selector a second
    /// time can create a fresh vertex without the evaluated value's source.
    fn binop(
        &mut self,
        op: BinOp,
        xv: &Value,
        yv: &Value,
        (exprs, sources, pos): ([ExprId; 2], [Option<VertexId>; 2], Pos),
    ) -> Value {
        // Go checks each operand for concreteness before combining errors.
        // A failed reference on one side must not hide an incomplete type on the other.
        let is_disj = |s: &Self, v: &Value| matches!(v, Value::Vertex(w) if s.store.v(s.store.deref(*w)).is_disjunction);
        let mut operand = |v, source| {
            let value = self.concrete(v);
            if matches!(value, Value::Bottom(_))
                || value.is_concrete_scalar()
                || self.composite(&value).is_some()
                || is_disj(self, &value)
            {
                value
            } else {
                self.incomplete_operand(op, &value, source, pos)
            }
        };
        let a = operand(xv, sources[0]);
        let b = operand(yv, sources[1]);
        match (&a, &b) {
            (Value::Bottom(x), Value::Bottom(y)) => {
                // If the right operand yields to a running resolver,
                // unblockTasks completes an earlier field lookup first.
                // Its own error remains on the selected field. Only the
                // unresolved scalar still produces a cycle on this retry.
                if let Some(left) = self.frozen_operand(x)
                    && let Some(right) = self.frozen_operand(y)
                    && self.resolver_running(right)
                    && self
                        .parked
                        .last()
                        .is_some_and(|c| self.waits_for_field(left, c.v))
                {
                    return b;
                }
                return Value::Bottom(crate::error::combine(x.clone(), y.clone()));
            }
            (Value::Bottom(_), _) => return a,
            (_, Value::Bottom(_)) => return b,
            _ => {}
        }
        // Go's `OpContext.concrete`: an operand that is an unresolved disjunction is reported
        // as such (after a value error of the other operand), both if both are.
        if is_disj(self, &a) || is_disj(self, &b) {
            let mut unresolved: Vec<Bottom> = Vec::new();
            for v in [&a, &b] {
                if is_disj(self, v) {
                    unresolved.push(self.unresolved_disjunction(v, pos));
                }
            }
            let mut first = unresolved.remove(0);
            first.children = unresolved.into_iter().map(Bottom::arc).collect();
            return Value::bottom(first);
        }
        if let Some(err) = self.invalid_operands(&a, &b, op.token(), false) {
            return Value::bottom(err.at(pos).primary());
        }
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let eq = self.values_equal(&a, &b);
            return Value::Bool(eq == (op == BinOp::Eq));
        }
        // Go's BinOp converts both operands independently for subtraction
        // and matching. An invalid left operand must not hide a bad pattern.
        if matches!(op, BinOp::Sub | BinOp::Match | BinOp::NotMatch) {
            let mut errors = Vec::new();
            let kinds = if op == BinOp::Sub {
                [Kind::NUMBER; 2]
            } else {
                [Kind::STRING, Kind::STRING | Kind::BYTES]
            };
            for (i, (v, raw)) in [(&a, xv), (&b, yv)].into_iter().enumerate() {
                let kind = self.kind_of(v);
                if kind.overlaps(kinds[i]) {
                    continue;
                }
                let mut msg = format!(
                    "cannot use {} (type {}) as type {}",
                    self.fmt_value(v),
                    kind.name(),
                    kinds[i].name()
                );
                if op == BinOp::Sub || i == 0 {
                    msg.push_str(" in ");
                    msg.push_str(op.token());
                }
                let err = Bottom::eval(msg)
                    .at(pos)
                    .primary()
                    .at_all(&self.operand_positions(raw, exprs[i], sources[i]))
                    .arc();
                errors.push(err);
            }
            if op != BinOp::Sub && matches!(b, Value::Str(_) | Value::Bytes(_)) {
                match Self::regexp_operand(&b) {
                    Ok(re) => {
                        if let Value::Str(text) = &a {
                            return Value::Bool(re.is_match(text) == (op == BinOp::Match));
                        }
                    }
                    Err(msg) => errors.push(Bottom::eval(msg).at(pos).primary().arc()),
                }
            }
            if let Some(err) = errors.into_iter().reduce(crate::error::combine) {
                return Value::Bottom(err);
            }
        }
        let r = match (op, &a, &b) {
            (BinOp::Add, Value::Num(x), Value::Num(y)) => return num(x.add(y)),
            (BinOp::Sub, Value::Num(x), Value::Num(y)) => return num(x.sub(y)),
            (BinOp::Mul, Value::Num(x), Value::Num(y)) => return num(x.mul(y)),
            (BinOp::Div, Value::Num(x), Value::Num(y)) => {
                if y.value().is_zero() {
                    // apd's Quo: 0/0 raises DivisionUndefined, x/0 DivisionByZero.
                    let what = if x.value().is_zero() {
                        "division undefined"
                    } else {
                        "division by zero"
                    };
                    // Go's `NewErrf`: positioned at the expression (`c.src`), primary.
                    return Value::bottom(
                        Bottom::eval(format!("failed arithmetic: {what}"))
                            .at(pos)
                            .primary(),
                    );
                }
                return num(x.quo(y));
            }
            (BinOp::Add, Value::Str(x), Value::Str(y)) => {
                if let Err(b) = self.check_string_size(x.len().saturating_add(y.len())) {
                    return Value::Bottom(b);
                }
                Some(Value::Str(Arc::from(format!("{x}{y}").as_str())))
            }
            (BinOp::Add, Value::Bytes(x), Value::Bytes(y)) => {
                if let Err(b) = self.check_string_size(x.len().saturating_add(y.len())) {
                    return Value::Bottom(b);
                }
                let mut v = x.to_vec();
                v.extend_from_slice(y);
                Some(Value::Bytes(Arc::from(v.as_slice())))
            }
            (BinOp::Mul, Value::Str(s), Value::Num(n))
            | (BinOp::Mul, Value::Num(n), Value::Str(s))
                if n.is_int() =>
            {
                return match self.repetition(n, "string multiplication", s.len()) {
                    Ok(k) => Value::Str(Arc::from(s.repeat(k).as_str())),
                    Err(b) => Value::Bottom(b),
                };
            }
            (BinOp::Mul, Value::Bytes(s), Value::Num(n))
            | (BinOp::Mul, Value::Num(n), Value::Bytes(s))
                if n.is_int() =>
            {
                return match self.repetition(n, "bytes multiplication", s.len()) {
                    Ok(k) => Value::Bytes(Arc::from(s.repeat(k).as_slice())),
                    Err(b) => Value::Bottom(b),
                };
            }
            (BinOp::Add, Value::Vertex(x), Value::Vertex(y))
                if self.store.v(self.store.deref(*x)).is_list
                    && self.store.v(self.store.deref(*y)).is_list =>
            {
                return Value::bottom(Bottom::eval(
                    "Addition of lists is superseded by list.Concat; see https://cuelang.org/e/v0.11-list-arithmetic",
                ));
            }
            (BinOp::Mul, Value::Num(n), Value::Vertex(w))
            | (BinOp::Mul, Value::Vertex(w), Value::Num(n))
                if n.is_int() && self.store.v(self.store.deref(*w)).is_list =>
            {
                return Value::bottom(Bottom::eval(
                    "Multiplication of lists is superseded by list.Repeat; see https://cuelang.org/e/v0.11-list-arithmetic",
                ));
            }
            (BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, _, _) => {
                let ord = match (&a, &b) {
                    (Value::Num(x), Value::Num(y)) => Some(x.compare(y)),
                    (Value::Str(x), Value::Str(y)) => Some(x.cmp(y)),
                    (Value::Bytes(x), Value::Bytes(y)) => Some(x.cmp(y)),
                    _ => None,
                };
                ord.map(|o| {
                    Value::Bool(match op {
                        BinOp::Lt => o == Ordering::Less,
                        BinOp::Le => o != Ordering::Greater,
                        BinOp::Gt => o == Ordering::Greater,
                        _ => o != Ordering::Less,
                    })
                })
            }
            (BinOp::And, Value::Bool(x), Value::Bool(y)) => Some(Value::Bool(*x && *y)),
            (BinOp::Or, Value::Bool(x), Value::Bool(y)) => Some(Value::Bool(*x || *y)),
            _ => None,
        };
        if let Some(v) = r {
            v
        } else {
            // Go's `NewErrf("invalid operands %s and %s to '%s' (type %s and %s)")`: at the
            // operation, then where the operands come from.
            let (sa, sb) = (self.fmt_value(&a), self.fmt_value(&b));
            let (ka, kb) = (self.kind_of(&a), self.kind_of(&b));
            let mut err = Self::invalid_binary_op(op.token(), (&sa, ka), (&sb, kb))
                .at(pos)
                .primary();
            for (i, v) in [xv, yv].into_iter().enumerate() {
                let ps = self.operand_positions(v, exprs[i], sources[i]);
                err = err.at_all(&ps);
            }
            Value::bottom(err)
        }
    }

    pub(super) fn invalid_binary_op(
        op: &str,
        (left, a): (&str, Kind),
        (right, b): (&str, Kind),
    ) -> Bottom {
        Bottom::eval(format!(
            "invalid operands {left} and {right} to '{op}' (type {} and {})",
            a.name(),
            b.name()
        ))
    }

    pub(super) fn regexp_operand(
        value: &Value,
    ) -> Result<Arc<cuecue_stdlib::text::regexp::Regexp>, String> {
        match value {
            Value::Str(pattern) => super::regexp(pattern),
            Value::Bytes(bytes) => {
                let pattern = std::str::from_utf8(bytes).map_err(|e| {
                    let bad = String::from_utf8_lossy(&bytes[e.valid_up_to()..]);
                    format!("invalid regexp: error parsing regexp: invalid UTF-8: `{bad}`")
                })?;
                super::regexp(pattern)
            }
            _ => unreachable!("checked the pattern kind"),
        }
    }

    /// A struct or list operand (Go's concrete composite values).
    fn composite(&self, v: &Value) -> Option<VertexId> {
        let Value::Vertex(w) = v else { return None };
        let w = self.store.deref(*w);
        let x = self.store.v(w);
        (x.is_struct || x.is_list).then_some(w)
    }

    /// Go's `BinOp` validates both composite operands. A bound checks the
    /// named field itself. Only inline operands use relative paths.
    pub(super) fn invalid_operands(
        &mut self,
        left: &Value,
        right: &Value,
        op: &str,
        bound: bool,
    ) -> Option<Bottom> {
        for (value, side, named) in [(left, "left", bound), (right, "right", false)] {
            let Some(w) = self.composite(value) else {
                continue;
            };
            let Err(errors) = self.export(w) else {
                continue;
            };
            let e = errors.into_iter().next()?;
            let path = e.err.path.clone().unwrap_or(e.path);
            let base = if named || self.rooted(w, None) {
                Vec::new()
            } else {
                self.path_of(w)
            };
            let rel = path.strip_prefix(base.as_slice()).unwrap_or(&path);
            let mut err = (*e.err).clone();
            if !rel.is_empty() {
                err.prepend(&self.path_string(rel));
            }
            let kind = self.kind_of(value).name();
            err.prepend(&format!(
                "invalid {side}-hand value to '{op}' (type {kind})"
            ));
            err.pos.clear();
            err.path = None;
            err.children.clear();
            return Some(err);
        }
        None
    }

    /// Go's `concreteIsPossible`: an operand that is a non-concrete literal value (`int`,
    /// `<=2`, `_`) can never become concrete, which is a permanent error.
    pub(crate) fn concrete_impossible(&mut self, op: &str, e: ExprId) -> Option<Value> {
        use crate::ir::Ir;
        let range = self.prog.ranges.get(&e).copied();
        let text = if let Some(name) = range {
            name.to_owned()
        } else if matches!(self.prog.ir(e), Ir::Basic(_) | Ir::Bound { .. } | Ir::Top) {
            self.fmt_expr(e)
        } else {
            return None;
        };
        let mut err = Bottom::eval(format!(
            "invalid operand {text} ('{op}' requires concrete value)"
        ));
        if range.is_some() {
            // A predeclared range has no source. Keep its path so an
            // enclosing expression does not supply a fallback position.
            err = err.primary();
            err.path = self.parked.last().map(|ctx| self.err_path(ctx.v));
        } else {
            err = err.at(self.prog.pos(e));
        }
        Some(Value::bottom(err))
    }

    /// Go's `NewErrf("non-concrete value %v in operand to %s", w, op)`: the operator's
    /// position first, then those of the operand's conjuncts.
    fn incomplete_operand(
        &mut self,
        op: BinOp,
        v: &Value,
        source: Option<VertexId>,
        pos: Pos,
    ) -> Value {
        let s = self.fmt_value(v);
        let mut b = Bottom::incomplete(format!(
            "non-concrete value {s} in operand to {}",
            op.token()
        ))
        .at(pos)
        .primary();
        // The operand's vertex: a scalar-valued reference evaluates to its value alone.
        let w = match v {
            Value::Vertex(w) => Some(*w),
            _ => source,
        };
        if let Some(w) = w {
            let w = self.selected_scalar_vertex(w);
            let selected = self.is_selected_default(w);
            if !selected {
                b = b.at_all(&self.conjunct_positions(w));
            }
            // appendNodePositions includes the source of the vertex's
            // base value as well as its leaf conjuncts. Top has no source.
            if self.store.v(w).kind != Kind::TOP {
                b = b.at_all(&self.value_pos(w));
            }
        }
        Value::bottom(b)
    }

    /// Structural equality of concrete values.
    pub(crate) fn values_equal(&mut self, a: &Value, b: &Value) -> bool {
        let a = self.concrete(a);
        let b = self.concrete(b);
        match (&a, &b) {
            (Value::Vertex(x), Value::Vertex(y)) => {
                if x == y {
                    return true;
                }
                let (x, y) = (self.store.deref(*x), self.store.deref(*y));
                let (xl, yl) = (self.store.v(x).is_list, self.store.v(y).is_list);
                let (xs, ys) = (self.store.v(x).is_struct, self.store.v(y).is_struct);
                if xl != yl || xs != ys {
                    return false;
                }
                let fa = self.data_arcs(x);
                let fb = self.data_arcs(y);
                if fa.len() != fb.len() {
                    return false;
                }
                for (l, av) in fa {
                    let Some(&(_, bv)) = fb.iter().find(|(m, _)| *m == l) else {
                        return false;
                    };
                    if !self.values_equal(&crate::value::Value::Vertex(av), &Value::Vertex(bv)) {
                        return false;
                    }
                }
                true
            }
            (Value::Num(x), Value::Num(y)) => x.compare(y).is_eq(),
            _ => crate::value::scalar_eq(&a, &b),
        }
    }

    /// Regular member arcs and list elements.
    pub(crate) fn data_arcs(&mut self, v: VertexId) -> Vec<(Label, VertexId)> {
        self.expand(v);
        self.known_data_arcs(self.store.deref(v))
    }

    pub(super) fn known_data_arcs(&self, v: VertexId) -> Vec<(Label, VertexId)> {
        self.store
            .v(v)
            .arcs
            .iter()
            .copied()
            .filter_map(|a| {
                let ax = self.store.v(a);
                (ax.label.is_data() && ax.arc_type == ArcType::Member).then_some((ax.label, a))
            })
            .collect()
    }

    /// Go's `SliceExpr.evaluate`: lists and bytes slice; index errors accumulate like Go's
    /// `c.uint64`, which records them and goes on with 0.
    pub(crate) fn slice(
        &mut self,
        x: ExprId,
        lo: Option<ExprId>,
        hi: Option<ExprId>,
        env: EnvId,
        pos: Pos,
    ) -> Value {
        let mut source = None;
        let subject = self.eval_with_source(x, env, ReadMode::Value, &mut source);
        let xv = self.concrete(&subject);
        if let Value::Vertex(w) = &xv {
            self.expand(*w);
        }
        let len = match &xv {
            Value::Bytes(b) => b.len(),
            b @ Value::Bottom(_) => return b.clone(),
            Value::Vertex(w) if self.store.v(self.store.deref(*w)).is_disjunction => {
                // Go: evaluating the subject records getDefault's error and yields nothing,
                // so both errors are reported, at the slice.
                let unresolved = self.unresolved_disjunction(&xv, pos);
                let s = self.fmt_expr(x);
                let mut b = Bottom::incomplete(format!("non-concrete slice subject {s}"))
                    .at(pos)
                    .primary()
                    .at(self.prog.pos(x));
                b.children.push(unresolved.arc());
                return Value::bottom(b);
            }
            Value::Vertex(w) if self.store.v(self.store.deref(*w)).is_list => {
                self.store.v(self.store.deref(*w)).arcs.len()
            }
            other => {
                let s = self.fmt_value(other);
                let k = self.kind_of(other);
                return Value::bottom(
                    Bottom::eval(format!("cannot slice {s} (type {})", k.name()))
                        .at(pos)
                        .primary()
                        .at_all(&self.operand_positions(&subject, x, source)),
                );
            }
        };
        let mut err: Option<Arc<Bottom>> = None;
        let mut index = |e: Option<ExprId>, dflt: u64, this: &mut Engine| -> u64 {
            let Some(e) = e else { return dflt };
            let mut source = None;
            let v = this.eval_with_source(e, env, ReadMode::Scalar, &mut source);
            // Go's evalState yields the error already recorded, so a later index is only
            // evaluated, not checked: only its own evaluation errors are added.
            let value = this.concrete(&v);
            if err.is_some() && !matches!(value, Value::Bottom(_)) {
                return 0;
            }
            let b = match value {
                Value::Num(n) if n.is_int() => {
                    if n.value().is_negative() {
                        Bottom::eval("cannot convert negative number to uint64")
                            .at(pos)
                            .primary()
                    } else if let Some(i) = n.to_int().and_then(|i| i.to_u64()) {
                        return i;
                    } else {
                        Bottom::eval(format!("cannot convert number {} to uint64", n.to_cue()))
                            .at(pos)
                            .primary()
                    }
                }
                // evalStateCI records a bottom returned directly, but leaves
                // an incomplete vertex intact. If Unwrap first reveals its
                // bottom in uint64, the conversion returns zero without
                // adding a second error to the enclosing slice.
                Value::Bottom(b)
                    if b.code == ErrCode::Incomplete
                        && source.is_some_and(|w| {
                            let node = this.store.v(w);
                            (node.shared && node.status < Status::Final)
                                || node.extra.as_ref().is_some_and(|x| x.temp_of == Some(e))
                        }) =>
                {
                    return 0;
                }
                Value::Bottom(b) => (*b).clone(),
                Value::Vertex(w) if this.store.v(this.store.deref(w)).is_disjunction => {
                    this.unresolved_disjunction(&Value::Vertex(w), pos)
                }
                other => {
                    // Go's typeErrorAs(v, IntKind, "slice index").
                    let s = this.fmt_value(&other);
                    let k = this.kind_of(&other);
                    let inputs = this.operand_positions(&v, e, source);
                    if !this.is_concrete_deep(&other) && k.overlaps(Kind::INT) {
                        Bottom::incomplete(format!("incomplete int in slice index: {s}"))
                            .at_all(&inputs)
                            .primary()
                    } else {
                        Bottom::eval(format!(
                            "cannot use {s} (type {}) as type int in slice index",
                            k.name()
                        ))
                        .at(pos)
                        .primary()
                        .at_all(&inputs)
                    }
                }
            };
            let b = b.arc();
            err = Some(match err.take() {
                Some(a) => crate::error::combine(a, b),
                None => b,
            });
            0
        };
        let l = index(lo, 0, self);
        let len = u64::try_from(len).unwrap_or(u64::MAX);
        let h = index(hi, len, self);
        // Conversion errors supply zero. Go still checks the resulting
        // range and evaluates its elements before combining the errors.
        let result = if h > len {
            Value::bottom(
                Bottom::eval(format!("index {h} out of range"))
                    .at(pos)
                    .primary(),
            )
        } else if l > h {
            Value::bottom(
                Bottom::eval(format!("invalid slice index: {l} > {h}"))
                    .at(pos)
                    .primary(),
            )
        } else {
            let range = usize::try_from(l).expect("bounded by length")
                ..usize::try_from(h).expect("bounded by length");
            match xv {
                Value::Bytes(b) => Value::Bytes(Arc::from(&b[range])),
                Value::Vertex(w) => self.slice_list(self.store.deref(w), range, env, pos),
                _ => unreachable!("checked slice subject"),
            }
        };
        match (err, result) {
            (Some(a), Value::Bottom(b)) => Value::Bottom(crate::error::combine(a, b)),
            (Some(b), _) => Value::Bottom(b),
            (None, v) => v,
        }
    }

    /// Go's SliceExpr.evaluate builds a list literal so close can find
    /// its elements. The literal has no source of its own.
    fn slice_list(
        &mut self,
        w: VertexId,
        range: std::ops::Range<usize>,
        env: EnvId,
        pos: Pos,
    ) -> Value {
        let elems = self.store.v(w).arcs[range]
            .iter()
            .copied()
            .map(crate::ir::ListElem::Vertex)
            .collect();
        let open_data = self.prog.open_lists.contains(&pos.file);
        let v = self.inline_list(elems, env, open_data);
        match self.fault(v) {
            Some((_, err)) => Value::Bottom(err),
            None => Value::Vertex(v),
        }
    }

    /// Slicing and `Context.NewList` both retain the input vertices in a
    /// positionless list literal. This preserves bindings and defaults.
    pub(crate) fn inline_list(
        &mut self,
        elems: Vec<crate::ir::ListElem>,
        env: EnvId,
        open_data: bool,
    ) -> VertexId {
        let lit = self.prog.add(
            crate::ir::Ir::List {
                elems,
                rest: None,
                open_data,
            },
            Pos::NONE,
        );
        let v = self.temp_vertex(crate::store::ConjExpr::Expr(lit), env);
        self.store.mark_temp(v, lit);
        self.stat_inline(v);
        self.finalize(v);
        v
    }
}

fn num(r: Result<crate::num::Num, crate::num::NumError>) -> Value {
    match r {
        Ok(n) => Value::Num(n),
        Err(e) => Value::bottom(Bottom::eval(format!("failed arithmetic: {e}"))),
    }
}

/// `adt.MaxRepeatCount`: the largest count of string and bytes multiplication.
const MAX_REPEAT_COUNT: u64 = 1_000_000;

/// Go's `OpContext.repeatCount`: the count `n` as a `uint64` no larger than
/// [`MAX_REPEAT_COUNT`].
fn repeat_count(n: &crate::num::Num, what: &str) -> Result<usize, Bottom> {
    let i = n
        .to_int()
        .ok_or_else(|| Bottom::eval(format!("cannot convert number {n} to uint64")))?;
    if i.is_negative() {
        return Err(Bottom::eval("cannot convert negative number to uint64"));
    }
    let k = i
        .to_u64()
        .ok_or_else(|| Bottom::eval(format!("cannot convert number {n} to uint64")))?;
    if k > MAX_REPEAT_COUNT {
        // Go's `AddErrf` at the expression (`c.pos()`).
        return Err(Bottom::eval(format!(
            "{what} count {k} exceeds limit of {MAX_REPEAT_COUNT}"
        ))
        .primary());
    }
    usize::try_from(k).map_err(|_| Bottom::eval(format!("cannot convert number {n} to uint64")))
}
