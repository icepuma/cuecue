//! Meeting scalars, kinds, bounds and validators into a vertex.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::engine::Engine;
use crate::error::Bottom;
use crate::ir::{BoundOp, ExprId, Pos};
use crate::kind::Kind;
use crate::store::{KindExpr, Status, VertexId};
use crate::value::{Value, scalar_eq};

// Only equality and pattern checks can run as soon as the scalar is
// known. Later constraints may still tighten an ordered bound.
fn immediate_bound(c: &Value) -> bool {
    matches!(
        c,
        Value::Bound(
            BoundOp::Eq | BoundOp::Ne | BoundOp::Match | BoundOp::NotMatch,
            ..
        )
    )
}

type OrderedBound<'a> = (usize, &'a Value, BoundOp, Pos);

impl Engine {
    /// Lower and upper bounds in Go's validateValue order.
    pub(super) fn ordered_bounds(&self, v: VertexId) -> [Option<OrderedBound<'_>>; 2] {
        let cs = self.store.v(v).constraints();
        let mut lo = None;
        let mut hi = None;
        for (i, (c, p)) in cs.iter().enumerate() {
            if let Value::Bound(op, x, ..) = c {
                match op {
                    BoundOp::Gt | BoundOp::Ge => lo = Some((i, x.as_ref(), *op, *p)),
                    BoundOp::Lt | BoundOp::Le => hi = Some((i, x.as_ref(), *op, *p)),
                    _ => {}
                }
            }
        }
        [lo, hi]
    }

    /// Unifies a non-vertex value into `v`'s scalar state.
    /// `def` is where the value came from (see `DefId`).
    pub(crate) fn meet(&mut self, v: VertexId, val: Value, pos: Pos, def: u32) {
        self.meet_with(v, val, pos, def, &mut |_| {});
    }

    /// [`Engine::meet`], running `typed` once the value's kind is met and before the value
    /// itself is (an error: first), as Go's `insertValueConjunct` unshares after
    /// `updateNodeType`: the vertex shared until then comes after the new kind.
    pub(crate) fn meet_with(
        &mut self,
        v: VertexId,
        val: Value,
        pos: Pos,
        def: u32,
        typed: &mut dyn FnMut(&mut Engine),
    ) {
        // Direct host conjuncts and reused scalar fields can bypass expression evaluation.
        if let Err(b) = self.check_scalar_size(&val) {
            self.add_err(v, b);
            return;
        }
        match val {
            Value::Top => {}
            Value::Bottom(mut b) => {
                typed(self);
                // processExpr both reports the bottom and inserts it as
                // a value. The combined error belongs to this expression.
                if b.child_error {
                    Arc::make_mut(&mut b).child_error = false;
                }
                let b = if b.pos.is_empty() && !(b.primary && b.path.is_some()) {
                    Arc::new((*b).clone().at(pos))
                } else {
                    b
                };
                self.add_err(v, b);
            }
            Value::Vertex(_) => {}
            Value::Basic(k) => {
                // A type adds nothing to the provenance of a concrete value already there.
                if !self.meet_kind(v, k, &val, pos, def) {
                    return;
                }
                typed(self);
                if self.store.v(v).scalar.is_none() {
                    self.note_pos(v, pos);
                }
            }
            Value::Bound(..) | Value::Validator(_) => {
                let k = self.constraint_kind(&val);
                if !self.meet_kind(v, k, &val, pos, def) {
                    return;
                }
                typed(self);
                // Builtin checks run after the remaining conjuncts have supplied
                // their validators and SimplifyValidator has merged equivalent ones.
                if !self.store.v(v).dynamic_binding
                    && immediate_bound(&val)
                    && let Some(s) = self.store.v(v).scalar.clone()
                {
                    if let Err(b) = self.check_constraint(&s, &val, pos) {
                        let ps = self.scalar_positions(v);
                        let b = self.constraint_error(v, b, &val, pos, &ps);
                        self.add_err(v, b.arc());
                    }
                    return;
                }
                let mut val = val;
                if let Value::Validator(vd) = &mut val
                    && def != 0
                {
                    Arc::make_mut(vd).close.def.id = def;
                }
                self.add_constraint(v, val, pos);
            }
            Value::Fn(_) | Value::Func(..) => {
                if self.meet_kind(v, Kind::FUNC, &val, pos, def) {
                    typed(self);
                    self.meet_func(v, val, pos, def);
                }
            }
            concrete => {
                let k = concrete.scalar_kind();
                if !self.meet_kind(v, k, &concrete, pos, def) {
                    return;
                }
                typed(self);
                if let Some(s) = self.store.v(v).scalar.clone() {
                    // BinOpBool requires a true boolean. NewBool consumes
                    // a pending context error instead of returning a bool,
                    // even when the scalar values compare equal.
                    let failed = self
                        .resolver_error
                        .take_if(|(owner, _)| *owner == v)
                        .is_some();
                    if failed || !scalar_eq(&s, &concrete) {
                        let msg = format!(
                            "conflicting values {} and {}",
                            self.fmt_value(&concrete),
                            self.fmt_value(&s)
                        );
                        // Go's reportConflict(n.scalar, v): the positions of the two values.
                        let mut ps = self.scalar_positions(v);
                        ps.push(pos);
                        self.def_positions(self.store.v(v).scalar_def, &mut ps);
                        self.def_positions(def, &mut ps);
                        self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
                    }
                    return;
                }
                let constraints = self.store.v(v).constraints().to_vec();
                for (c, cp) in &constraints {
                    if !self.store.v(v).dynamic_binding
                        && immediate_bound(c)
                        && let Err(b) = self.check_constraint(&concrete, c, *cp)
                    {
                        let b = self.constraint_error(v, b, c, *cp, &[pos]);
                        self.add_err(v, b.arc());
                        return;
                    }
                }
                self.set_scalar(v, concrete, pos, def);
            }
        }
    }

    /// Go's `nodeContext.addValueConjunct` for a function value or builtin: merged with a
    /// function or builtin already there (`mergeFuncValues`, `mergeBuiltinFunc`,
    /// `mergeBuiltins`), else conflicting.
    fn meet_func(&mut self, v: VertexId, val: Value, pos: Pos, def: u32) {
        if let Value::Fn(f) = &val {
            self.schedule_default_check(f.head, v);
        }
        let Some(s) = self.store.v(v).scalar.clone() else {
            self.set_scalar(v, val, pos, def);
            return;
        };
        let merged = match (&s, &val) {
            (Value::Fn(y), Value::Fn(x)) => self
                .merge_func_values(y, x, &[self.store.v(v).scalar_def, def])
                .map(|z| z.map(|z| Value::Fn(Arc::new(z)))),
            (Value::Func(b, tb), Value::Fn(x)) | (Value::Fn(x), Value::Func(b, tb)) => self
                .merge_builtin_func(*b, tb, x)
                .map(|z| z.map(|z| Value::Func(*b, z))),
            (Value::Func(b, tb), Value::Func(a, ta)) => self
                .merge_builtins((*a, ta), (*b, tb))
                .map(|z| z.map(|z| Value::Func(*a, z))),
            _ => Ok(None),
        };
        match merged {
            Ok(Some(z)) => {
                self.store.vm(v).scalar = Some(z);
                self.note_pos(v, pos);
            }
            Ok(None) => {
                let msg = format!(
                    "conflicting values {} and {}",
                    self.fmt_value(&val),
                    self.fmt_value(&s)
                );
                // Go's reportConflict uses the function literals, including
                // for partial applications. The call site is for binding errors.
                let mut ps = Vec::new();
                for value in [&s, &val] {
                    if let Value::Fn(f) = value {
                        ps.push(self.prog.pos(f.head.lit));
                    }
                }
                self.def_positions(self.store.v(v).scalar_def, &mut ps);
                self.def_positions(def, &mut ps);
                self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
            }
            Err(b) if b.wrap > 0 => {
                // An error wrapping another (Go's `errors.Wrapf`, such as conflicting
                // defaults) keeps its positions; only where the value was added is noted.
                let mut ps = Vec::new();
                self.def_positions(def, &mut ps);
                self.add_err(v, (*b).clone().at_all(&ps).arc());
            }
            Err(b) => {
                // Go's `NewErrf`: at the conjunct being added (`c.src`), then `AddPosition`
                // of the value there and of the one added; a builtin has none. An error placed
                // already (Go's `NewPosf`) has no `c.src`.
                let mut src = vec![pos];
                if pos.is_none() {
                    src.clear();
                    self.def_positions(def, &mut src);
                }
                let mut b = (*b).clone();
                if let Some(&p) = src.first()
                    && !b.primary
                {
                    b = b.at(p).primary();
                }
                for x in [&s, &val] {
                    if let Value::Fn(f) = x {
                        b = b.at(self.prog.pos(f.head.lit));
                    }
                }
                self.add_err(v, b.arc());
            }
        }
    }

    /// The error of a bound at `cp` failing for the scalar of `v` at `vals`.
    pub(super) fn constraint_error(
        &self,
        v: VertexId,
        b: Bottom,
        c: &Value,
        cp: Pos,
        vals: &[Pos],
    ) -> Bottom {
        // A regexp compilation error belongs to the pattern alone.
        if matches!(c, Value::Bound(..)) && b.primary {
            return b;
        }
        let mut rest = vals.to_vec();
        rest.extend(self.check_positions(v, c));
        bound_first(b, c, cp, &rest)
    }

    /// The further positions of a failed check `c` of `v`. Go validates `=~`, `!~`, `!=`
    /// and `==` against the node in `runChecks`, and `NewPosf` adds the node's leaf
    /// conjuncts (`appendNodePositions`); a lower or upper bound is checked against the
    /// scalar in `validateValue` and adds none.
    fn check_positions(&self, v: VertexId, c: &Value) -> Vec<Pos> {
        match c {
            Value::Bound(BoundOp::Lt | BoundOp::Le | BoundOp::Gt | BoundOp::Ge, ..) => Vec::new(),
            // BinOp reports a type error on the scalar itself. Only a
            // successful string conversion can lead to an out-of-bound error
            // with all the positions of the enclosing vertex.
            Value::Bound(BoundOp::Match | BoundOp::NotMatch, arg, ..)
                if !matches!(arg.as_ref(), Value::Str(_)) =>
            {
                Vec::new()
            }
            Value::Bound(..) => self
                .conjunct_positions(v)
                .into_iter()
                .filter(|p| !p.is_none())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The positions of the scalar of `v` (Go's `n.scalar`): those noted from when it was
    /// set; a type noted before it has no place in its conflicts.
    pub(crate) fn scalar_positions(&self, v: VertexId) -> Vec<Pos> {
        let vx = self.store.v(v);
        let from = vx.extra.as_ref().map_or(0, |e| e.scalar_from as usize);
        vx.pos.get(from..).unwrap_or_default().to_vec()
    }

    fn set_scalar(&mut self, v: VertexId, val: Value, pos: Pos, def: u32) {
        let x = self.store.vm(v);
        if !x.pos.is_empty() {
            x.extra().scalar_from = u32::try_from(x.pos.len()).unwrap_or(u32::MAX);
        }
        x.scalar = Some(val);
        x.scalar_pos = pos;
        x.scalar_def = def;
        if !pos.is_none() {
            Self::push_pos(&mut x.pos, pos);
        }
    }

    fn push_pos(positions: &mut Vec<Pos>, pos: Pos) {
        if positions.is_empty() {
            positions.reserve_exact(2);
        }
        positions.push(pos);
    }

    fn note_pos(&mut self, v: VertexId, pos: Pos) {
        if !pos.is_none() {
            let vx = self.store.vm(v);
            if !vx.pos.contains(&pos) {
                Self::push_pos(&mut vx.pos, pos);
            }
        }
    }

    /// The kinds a constraint admits.
    pub(crate) fn constraint_kind(&self, val: &Value) -> Kind {
        match val {
            Value::Validator(f) => self
                .registry
                .func(f.func)
                .and_then(|f| f.params.first().copied())
                .unwrap_or(Kind::TOP),
            Value::Bound(BoundOp::Eq | BoundOp::Ne, arg, ..) => match arg.as_ref() {
                Value::Vertex(w) => self.store.v(self.store.deref(*w)).kind,
                _ => val.scalar_kind(),
            },
            other => other.scalar_kind(),
        }
    }

    /// Restricts the kind of `v`; reports a conflict and returns false if nothing is left.
    pub(super) fn meet_kind(
        &mut self,
        v: VertexId,
        k: Kind,
        val: &Value,
        pos: Pos,
        def: u32,
    ) -> bool {
        let old = self.store.v(v).kind;
        // Go's updateNodeType: once the kinds conflicted, later values add no conflict.
        if k.is_bottom() || self.kind_conflicted(v) {
            return false;
        }
        let new = old.meet(k);
        if new.is_bottom() {
            // Go's updateNodeType: reportConflict(n.kindExpr, v, n.kind, k).
            let a = self.describe(v);
            let b = match self.cur_range {
                Some(r) => self.prog.ranges[&r].to_owned(),
                None if let Value::Vertex(w) = val => self.fmt_terms(*w),
                None => self.fmt_value(val),
            };
            let msg = format!(
                "conflicting values {a} and {b} (mismatched types {} and {})",
                old.name(),
                k.name()
            );
            let mut ps = self.kind_positions(v);
            ps.push(pos);
            self.def_positions(self.store.v(v).kind_def, &mut ps);
            self.def_positions(def, &mut ps);
            self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
            self.store.vm(v).extra().kind_conflict = true;
            return false;
        }
        // Go's updateNodeType: `if n.kind != kind || n.kindExpr == nil { n.kindExpr = v }`.
        let vx = self.store.vm(v);
        if new != old || vx.kind_expr == KindExpr::None {
            vx.kind_pos = pos;
            vx.kind_expr = match (self.cur_range, val) {
                (Some(r), _) => KindExpr::Range(r),
                (None, Value::Basic(k)) => KindExpr::Basic(*k),
                (None, Value::Vertex(w)) => KindExpr::Terms(*w),
                (None, Value::Bound(..) | Value::Validator(_)) => {
                    vx.checks_mut().kind_constraint = Some(val.clone());
                    KindExpr::Constraint
                }
                _ => KindExpr::Scalar,
            };
        }
        vx.kind = new;
        vx.kind_def = def;
        true
    }

    pub(crate) fn kind_conflicted(&self, v: VertexId) -> bool {
        (self.store.v(v).extra.as_ref()).is_some_and(|e| e.kind_conflict)
    }

    /// The positions of what set the kind of `v`, for a kind conflict (Go's reportConflict:
    /// `appendNodePositions` of the kind expression).
    fn kind_positions(&self, v: VertexId) -> Vec<Pos> {
        let vx = self.store.v(v);
        if let KindExpr::Vertex(w) = vx.kind_expr {
            return self.node_positions(w);
        }
        if vx.kind_expr != KindExpr::None {
            return if vx.kind_pos.is_none() {
                Vec::new()
            } else {
                vec![vx.kind_pos]
            };
        }
        let mut ps = vx.pos.clone();
        // The kind expression is the struct or list literal (Go's `Pos(n.kindExpr)`).
        if let Some(e) = self.kind_literal(v) {
            ps.push(self.prog.pos(e));
        }
        ps
    }

    /// The struct or list literal that set the kind of `v`, when it describes `v`.
    fn kind_literal(&self, v: VertexId) -> Option<ExprId> {
        let vx = self.store.v(v);
        if vx.scalar.is_some() || !vx.constraints().is_empty() || !(vx.is_list || vx.is_struct) {
            return None;
        }
        vx.extra.as_ref().and_then(|e| e.literal)
    }

    /// Kind restriction from a struct or list literal.
    pub(crate) fn meet_kind_only(
        &mut self,
        v: VertexId,
        k: Kind,
        lit: Option<ExprId>,
        pos: Pos,
        def: u32,
    ) {
        let old = self.store.v(v).kind;
        if self.kind_conflicted(v) {
            return;
        }
        let new = old.meet(k);
        if new.is_bottom() {
            let existing = self.describe(v);
            let what = lit.map_or_else(|| k.name(), |e| self.fmt_expr(e));
            let msg = format!(
                "conflicting values {existing} and {what} (mismatched types {} and {})",
                old.name(),
                k.name()
            );
            let mut ps = self.kind_positions(v);
            ps.push(pos);
            self.def_positions(self.store.v(v).kind_def, &mut ps);
            self.def_positions(def, &mut ps);
            self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
            self.store.vm(v).extra().kind_conflict = true;
            return;
        }
        let lit_pos = lit.map_or(pos, |e| self.prog.pos(e));
        let vx = self.store.vm(v);
        if new != old || vx.kind_expr == KindExpr::None {
            vx.kind_expr = KindExpr::Literal;
            vx.kind_pos = lit_pos;
        }
        vx.kind = new;
        vx.kind_def = def;
        if let Some(e) = lit {
            self.store.vm(v).extra().literal.get_or_insert(e);
        }
        if !pos.is_none() && k == Kind::LIST {
            self.note_pos(v, pos);
        }
    }

    /// A short description of the current value of `v` for messages.
    pub(crate) fn describe(&mut self, v: VertexId) -> String {
        let vx = self.store.v(v);
        // Go's reportConflict names the kind expression.
        match vx.kind_expr {
            KindExpr::Basic(k) => return k.name(),
            KindExpr::Range(r) => return self.prog.ranges[&r].to_owned(),
            KindExpr::Constraint => {
                if let Some(c) = vx.checks().and_then(|e| e.kind_constraint.clone()) {
                    return self.fmt_value(&c);
                }
            }
            KindExpr::Vertex(w) => return self.fmt_value(&Value::Vertex(w)),
            KindExpr::Terms(w) => return self.fmt_terms(w),
            KindExpr::Literal => {
                if let Some(e) = vx.extra.as_ref().and_then(|e| e.literal) {
                    return self.fmt_expr(e);
                }
            }
            KindExpr::None | KindExpr::Scalar => {}
        }
        if let Some(s) = vx.scalar.clone() {
            return self.fmt_value(&s);
        }
        if let Some((c, _)) = vx.constraints().first().cloned() {
            return self.fmt_value(&c);
        }
        if vx.is_list || vx.is_struct {
            return if vx.is_list { "list" } else { "struct" }.into();
        }
        vx.kind.name()
    }

    fn add_constraint(&mut self, v: VertexId, c: Value, pos: Pos) {
        let existing = self.store.v(v).constraints().to_vec();
        for (i, (e, _)) in existing.iter().enumerate() {
            if let (Value::Bound(eo, ev, ..), Value::Bound(co, cv, ..)) = (e, &c) {
                // Go SimplifyBounds compares the incoming bound to the old one.
                // For equal endpoints a strict incoming bound wins the tie.
                let cmp = match (eo, co) {
                    (BoundOp::Gt | BoundOp::Ge, BoundOp::Gt) => Some(BoundOp::Ge),
                    (BoundOp::Gt | BoundOp::Ge, BoundOp::Ge) => Some(BoundOp::Gt),
                    (BoundOp::Lt | BoundOp::Le, BoundOp::Lt) => Some(BoundOp::Le),
                    (BoundOp::Lt | BoundOp::Le, BoundOp::Le) => Some(BoundOp::Lt),
                    _ => None,
                };
                if let Some(op) = cmp {
                    if self.bound_holds(op, cv, ev).unwrap_or(false) {
                        let cs = &mut self.store.vm(v).checks_mut().constraints;
                        cs.remove(i);
                        cs.push((c, pos));
                    }
                    return;
                }
            }
            if self.same_constraint(v, &c, e) {
                // Go's SimplifyValidator finalizes both arguments. Re-entering
                // an ancestor runs the scalar's installed check before it can
                // be replaced. Our finalizer stops at an active ancestor, so
                // leave that check for run_checks to execute once.
                if let (Value::Validator(old), Value::Validator(new)) = (e, &c)
                    && self.store.v(v).scalar.is_some()
                    && old.args.iter().chain(&new.args).any(|arg| {
                        matches!(arg, Value::Vertex(w)
                            if self.store.v(*w).status == Status::Finalizing
                                && self.is_ancestor(*w, v))
                    })
                {
                    return;
                }
                if let Some(slot) = self.store.vm(v).checks_mut().constraints.get_mut(i) {
                    *slot = (c, pos);
                }
                return;
            }
            // Go's SimplifyBounds: `!=a` is implied by a bound of another kind that `a`
            // does not satisfy (`!="b" & =~"c"` is `=~"c"`).
            if let (Value::Bound(eo, ev, ..), Value::Bound(co, cv, ..)) = (e, &c)
                && (*eo == BoundOp::Ne) != (*co == BoundOp::Ne)
            {
                if *eo == BoundOp::Ne {
                    if !self.bound_holds(*co, ev, cv).unwrap_or(false) {
                        self.store.vm(v).checks_mut().constraints[i] = (c, pos);
                        return;
                    }
                } else if !self.bound_holds(*eo, cv, ev).unwrap_or(false) {
                    return;
                }
            }
        }
        self.store.vm(v).checks_mut().constraints.push((c, pos));
    }

    fn same_constraint(&mut self, owner: VertexId, a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Validator(x), Value::Validator(y)) => {
                // Go's SimplifyValidator finalizes each argument before structural comparison.
                if Arc::ptr_eq(x, y) {
                    return true;
                }
                if x.func != y.func || x.args.len() != y.args.len() {
                    return false;
                }
                // Compare in order. A mismatch must not start any later
                // schema or force it to read the active constraint.
                // Go calls SimplifyValidator with the incoming check first.
                self.comparing_validators.push((owner, x.src));
                let same = x.args.iter().zip(&y.args).all(|(p, q)| {
                    for arg in [p, q] {
                        if let Value::Vertex(w) = arg {
                            self.finalize(*w);
                        }
                    }
                    self.same_value(p, q)
                });
                self.comparing_validators.pop();
                same
            }
            (Value::Bound(o1, v1, ..), Value::Bound(o2, v2, ..)) => {
                // SimplifyBounds uses CUE equality, including across numeric kinds.
                o1 == o2 && scalar_eq(v1, v2)
            }
            _ => false,
        }
    }

    /// Go validates the scalar against the surviving lower and upper
    /// bounds only after every conjunct has tightened the range.
    pub(crate) fn check_bounds(&mut self, v: VertexId) {
        let indices = self.ordered_bounds(v).map(|bound| bound.map(|b| b.0));
        if indices == [None, None] {
            return;
        }
        if indices.iter().all(Option::is_some)
            && let Some(b) = self.range_conflict(v)
        {
            self.add_err(v, b.arc());
            return;
        }
        let Some(value) = self.store.v(v).scalar.clone() else {
            // Go's validateValue installs the struct marker even after
            // updateNodeType found a conflict. The bounds already on the
            // node still compare against that struct, whose kind is bottom.
            if self.store.v(v).is_struct && self.kind_conflicted(v) {
                let snapshot = self.message_value(v);
                let left = self.fmt_value(&Value::Vertex(snapshot));
                let positions = self.node_positions(v);
                for i in indices.into_iter().flatten() {
                    let (c, pos) = self.store.v(v).constraints()[i].clone();
                    let Value::Bound(op, arg, source) = &c else {
                        unreachable!("ordered bound")
                    };
                    let right = self.fmt_value(arg);
                    let b = Self::invalid_binary_op(
                        op.token(),
                        (&left, Kind::BOTTOM),
                        (&right, arg.scalar_kind()),
                    )
                    .at(*source);
                    self.add_err(v, bound_first(b, &c, pos, &positions).arc());
                }
            }
            return;
        };
        // An intermediate cross product has not received all its
        // conjuncts. Go runs validateValue once the node is complete.
        if self
            .store
            .v(v)
            .extra
            .as_ref()
            .is_some_and(|e| e.attempt_only)
        {
            return;
        }
        for i in indices.into_iter().flatten() {
            let (c, pos) = self.store.v(v).constraints()[i].clone();
            if let Err(b) = self.check_constraint(&value, &c, pos) {
                let b = self.constraint_error(v, b, &c, pos, &self.scalar_positions(v));
                self.add_err(v, b.arc());
            }
        }
    }

    /// Detects empty numeric ranges. As in Go's `SimplifyBounds`, `>=x & <=x` keeps both
    /// bounds: it is not the concrete `x`.
    /// Checks that the lower and upper bound of `v` admit a value of its kind, once its kind
    /// is known (Go checks them with the node's kind, whatever the order of the conjuncts).
    fn range_conflict(&mut self, v: VertexId) -> Option<Bottom> {
        let [Some((li, l, lop, lp)), Some((hi_, h, hop, hp))] = self.ordered_bounds(v) else {
            return None;
        };
        // The error is at the bound added last, then the other one.
        let (newest, other) = if li > hi_ { (lp, hp) } else { (hp, lp) };
        // Go's SimplifyBounds for a lower and an upper bound, with the node's kind.
        let k = self.store.v(v).kind;
        let closed = lop == BoundOp::Ge && hop == BoundOp::Le;
        let ord = match (l, h) {
            (Value::Str(a), Value::Str(b)) if k == Kind::STRING => Some(("string", a.cmp(b))),
            (Value::Bytes(a), Value::Bytes(b)) if k == Kind::BYTES => Some(("bytes", a.cmp(b))),
            _ => None,
        };
        let msg = if let Some((what, o)) = ord {
            match o {
                Ordering::Less => return None,
                Ordering::Equal if closed => return None,
                _ => format!("incompatible {what} bounds {{hi}} and {{lo}}"),
            }
        } else if let (Value::Num(ln), Value::Num(hn)) = (l, h) {
            Self::num_bounds_conflict(k, ln, lop, hn, hop)?.to_owned()
        } else {
            return None;
        };
        let upper = Value::Bound(hop, Arc::new(h.clone()), crate::ir::Pos::NONE);
        let fl = self.fmt_value(&Value::Bound(
            lop,
            Arc::new(l.clone()),
            crate::ir::Pos::NONE,
        ));
        let fh = self.fmt_value(&upper);
        let msg = msg.replace("{lo}", &fl).replace("{hi}", &fh);
        Some(Bottom::eval(msg).at(newest).primary().at(other))
    }

    /// The message of Go's `SimplifyBounds` for numeric bounds `lo` and `hi` that admit no
    /// value of kind `k`, with `{lo}` and `{hi}` for the bounds.
    fn num_bounds_conflict(
        k: Kind,
        ln: &crate::num::Num,
        lop: BoundOp,
        hn: &crate::num::Num,
        hop: BoundOp,
    ) -> Option<&'static str> {
        use crate::num::Num;
        let int = !k.overlaps(Kind::FLOAT);
        // For integers a bound with decimal places moves to the next integer inside it.
        let adjust = |n: &Num, up: bool| -> Option<Num> {
            if !int || n.value().exponent() >= 0 {
                return Some(n.clone());
            }
            let i = if up {
                cuecue_num::math::ceil(n)
            } else {
                cuecue_num::math::floor(n)
            };
            i.ok().map(|i| Num::from_int(&i))
        };
        let lo = adjust(ln, lop == BoundOp::Ge)?;
        let hi = adjust(hn, hop == BoundOp::Lt)?;
        let d = hi.sub(&lo).ok()?;
        let incompatible = if k == Kind::INT {
            "incompatible integer bounds {hi} and {lo}"
        } else {
            "incompatible number bounds {hi} and {lo}"
        };
        let closed = lop == BoundOp::Ge && hop == BoundOp::Le;
        match d.compare(&Num::int(0)) {
            Ordering::Less => Some(incompatible),
            Ordering::Equal if closed => None,
            Ordering::Equal => Some(incompatible),
            Ordering::Greater
                if int
                    && lop == BoundOp::Gt
                    && hop == BoundOp::Lt
                    && d.compare(&Num::int(1)) == Ordering::Equal =>
            {
                Some("incompatible integer bounds {lo} and {hi}")
            }
            Ordering::Greater => None,
        }
    }

    /// Checks a concrete value against a bound or validator.
    pub(crate) fn check_constraint(
        &mut self,
        val: &Value,
        c: &Value,
        pos: Pos,
    ) -> Result<(), Bottom> {
        match c {
            Value::Bound(op, b, src) => {
                if matches!(op, BoundOp::Match | BoundOp::NotMatch) && !matches!(val, Value::Str(_))
                {
                    let mut err = Bottom::eval(format!(
                        "cannot use {} (type {}) as type string in {}",
                        self.fmt_value(val),
                        self.kind_of(val).name(),
                        op.token()
                    ));
                    // BinOp checks the pattern even if the text is invalid.
                    let pattern_error = match b.as_ref() {
                        Value::Bytes(_) | Value::Str(_) => {
                            Self::regexp_operand(b).err().map(Bottom::eval)
                        }
                        _ => Some(
                            Bottom::eval(format!(
                                "cannot use {} (type {}) as type (string|bytes)",
                                self.fmt_value(b),
                                self.kind_of(b).name()
                            ))
                            .at(*src),
                        ),
                    };
                    if let Some(e) = pattern_error {
                        err.children.push(e.first_at(pos).primary_if_placed().arc());
                    }
                    return Err(err);
                }
                if self
                    .bound_holds(*op, val, b)
                    .map_err(|e| e.at(pos).primary_if_placed())?
                {
                    Ok(())
                } else {
                    Err(Bottom::eval(format!(
                        "invalid value {} (out of bound {})",
                        self.fmt_value(val),
                        self.fmt_value(c)
                    )))
                }
            }
            Value::Validator(vd) => self.run_validator(vd, val, &mut Vec::new()),
            Value::Basic(k) => {
                if val.scalar_kind().leq(*k) {
                    Ok(())
                } else {
                    Err(Bottom::eval(format!(
                        "conflicting values {} and {}",
                        self.fmt_value(val),
                        k.name()
                    )))
                }
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn bound_holds(
        &mut self,
        op: BoundOp,
        val: &Value,
        b: &Value,
    ) -> Result<bool, Bottom> {
        let ord = || -> Option<Ordering> {
            match (val, b) {
                (Value::Num(x), Value::Num(y)) => Some(x.compare(y)),
                (Value::Str(x), Value::Str(y)) => Some(x.cmp(y)),
                (Value::Bytes(x), Value::Bytes(y)) => Some(x.cmp(y)),
                _ => None,
            }
        };
        Ok(match op {
            BoundOp::Lt => ord() == Some(Ordering::Less),
            BoundOp::Le => matches!(ord(), Some(Ordering::Less | Ordering::Equal)),
            BoundOp::Gt => ord() == Some(Ordering::Greater),
            BoundOp::Ge => matches!(ord(), Some(Ordering::Greater | Ordering::Equal)),
            BoundOp::Ne => !self.values_equal(val, b),
            BoundOp::Eq => self.values_equal(val, b),
            BoundOp::Match | BoundOp::NotMatch => {
                let (Value::Str(s), Value::Str(re)) = (val, b) else {
                    return Ok(false);
                };
                let m = super::regexp(re).map_err(Bottom::eval)?.is_match(s);
                m == (op == BoundOp::Match)
            }
        })
    }

    /// Whether a pattern matches a concrete label or covers every string label.
    /// A bound can test one string, but never covers the wildcard.
    pub(super) fn value_admits(&mut self, filter: &Value, val: &Value) -> Result<bool, Bottom> {
        Ok(match filter {
            Value::Top => true,
            Value::Bottom(_) => false,
            Value::Basic(k) => val.scalar_kind().leq(*k),
            Value::Bound(op, arg, _) => {
                !matches!(val, Value::Basic(_))
                    && self.constraint_kind(filter).overlaps(val.scalar_kind())
                    && self.bound_holds(*op, val, arg)?
            }
            Value::Validator(_) => {
                !matches!(val, Value::Basic(_))
                    && self.constraint_kind(filter).overlaps(val.scalar_kind())
                    && self.check_constraint(val, filter, Pos::NONE).is_ok()
            }
            Value::Vertex(w) => {
                self.expand(*w);
                let x = self.store.v(self.store.deref(*w));
                if x.is_disjunction {
                    let ds: Vec<Value> = x.disjuncts().iter().map(|d| d.value.clone()).collect();
                    for d in ds {
                        if self.value_admits(&d, val)? {
                            return Ok(true);
                        }
                    }
                    return Ok(false);
                }
                if x.err.is_some() || x.is_struct || x.is_list {
                    return Ok(false);
                }
                if let Some(s) = x.scalar.clone() {
                    return self.value_admits(&s, val);
                }
                if !val.scalar_kind().leq(x.kind) {
                    return Ok(false);
                }
                let constraints = x.constraints().to_vec();
                for (constraint, _) in constraints {
                    if !self.value_admits(&constraint, val)? {
                        return Ok(false);
                    }
                }
                true
            }
            concrete => scalar_eq(concrete, val) && concrete.scalar_kind() == val.scalar_kind(),
        })
    }
}

/// Go reports a failed bound or validator at the constraint first (its primary position,
/// as `validateWithBuiltin`'s `NewPosf(src, …)`), then the positions it wraps and the value.
fn bound_first(b: Bottom, c: &Value, cp: crate::ir::Pos, rest: &[crate::ir::Pos]) -> Bottom {
    match c {
        // A predeclared range (int8, uint) has no source. Go's AddPosition
        // lists the value as an input without making it the primary position.
        Value::Bound(..) if cp.is_none() => b.at_all(rest),
        // The bound is both the source of the check and an argument to it.
        Value::Bound(..) => b.first_at(cp).primary().at(cp).at_all(rest),
        // A bare validator (`uuid.Valid`) has no call, so no position of its own.
        Value::Validator(vd) if !vd.src.is_none() => b.first_at(cp).at_all(rest).primary(),
        _ => b.at(cp).at_all(rest),
    }
}
