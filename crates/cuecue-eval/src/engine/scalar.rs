//! Meeting scalars, kinds, bounds and validators into a vertex.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::engine::Engine;
use crate::error::Bottom;
use crate::ir::{BoundOp, ExprId, Pos};
use crate::kind::Kind;
use crate::store::VertexId;
use crate::value::{Value, scalar_eq};

impl Engine {
    /// Unifies a non-vertex value into `v`'s scalar state.
    pub(crate) fn meet(&mut self, v: VertexId, val: Value, pos: Pos) {
        match val {
            Value::Top => {}
            Value::Bottom(b) => {
                let b = if b.pos.is_empty() {
                    Arc::new((*b).clone().at(pos))
                } else {
                    b
                };
                self.add_err(v, b);
            }
            Value::Vertex(_) => {}
            Value::Basic(k) => {
                // A type adds nothing to the provenance of a concrete value already there.
                if self.meet_kind(v, k, &val, pos) && self.store.v(v).scalar.is_none() {
                    self.note_pos(v, pos);
                }
            }
            Value::Bound(..) | Value::Validator(_) => {
                let k = self.constraint_kind(&val);
                if !self.meet_kind(v, k, &val, pos) {
                    return;
                }
                if let Some(s) = self.store.v(v).scalar.clone() {
                    if let Err(b) = self.check_constraint(&s, &val) {
                        let ps = self.store.v(v).pos.clone();
                        let b = self.constraint_error(v, b, &val, pos, &ps);
                        self.add_err(v, b.arc());
                    }
                    return;
                }
                self.add_constraint(v, val, pos);
            }
            Value::Fn(f) => self.meet_fn(v, &f, pos),
            concrete => {
                let k = concrete.scalar_kind();
                if !self.meet_kind(v, k, &concrete, pos) {
                    return;
                }
                if let Some(s) = self.store.v(v).scalar.clone() {
                    if !scalar_eq(&s, &concrete) {
                        let msg = format!(
                            "conflicting values {} and {}",
                            self.fmt_value(&concrete),
                            self.fmt_value(&s)
                        );
                        let mut ps = self.store.v(v).pos.clone();
                        ps.push(pos);
                        self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
                    }
                    return;
                }
                let constraints = self.store.v(v).constraints().to_vec();
                for (c, cp) in &constraints {
                    if let Err(b) = self.check_constraint(&concrete, c) {
                        let b = self.constraint_error(v, b, c, *cp, &[pos]);
                        self.add_err(v, b.arc());
                        return;
                    }
                }
                let vx = self.store.vm(v);
                vx.scalar = Some(concrete);
                vx.scalar_pos = pos;
                if !pos.is_none() {
                    vx.pos.push(pos);
                }
            }
        }
    }

    /// Go's `nodeContext.addValueConjunct` for a function value: merged with a function or
    /// builtin already there (`mergeFuncValues`, `mergeBuiltinFunc`), else conflicting.
    fn meet_fn(&mut self, v: VertexId, f: &Arc<crate::value::FuncValue>, pos: Pos) {
        let val = Value::Fn(f.clone());
        if !self.meet_kind(v, Kind::FUNC, &val, pos) {
            return;
        }
        self.schedule_default_check(f.head, v);
        let Some(s) = self.store.v(v).scalar.clone() else {
            let vx = self.store.vm(v);
            vx.scalar = Some(val);
            vx.scalar_pos = pos;
            if !pos.is_none() {
                vx.pos.push(pos);
            }
            return;
        };
        let merged = match &s {
            Value::Fn(y) => self.merge_func_values(y, f),
            _ => Ok(None),
        };
        match merged {
            Ok(Some(z)) => {
                self.store.vm(v).scalar = Some(Value::Fn(Arc::new(z)));
                self.note_pos(v, pos);
            }
            Ok(None) => {
                let msg = format!(
                    "conflicting values {} and {}",
                    self.fmt_value(&val),
                    self.fmt_value(&s)
                );
                let mut ps = self.store.v(v).pos.clone();
                ps.push(pos);
                self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
            }
            Err(b) => {
                let mut ps = self.store.v(v).pos.clone();
                ps.push(pos);
                self.add_err(v, (*b).clone().at_all(&ps).arc());
            }
        }
    }

    /// The error of constraint `c` at `cp` failing for the value of `v` at `vals`. A failed
    /// validator names the vertex it validates (Go validates the node, not its scalar), so it is
    /// reported at the vertex's positions instead of the validator's.
    fn constraint_error(&self, v: VertexId, b: Bottom, c: &Value, cp: Pos, vals: &[Pos]) -> Bottom {
        if let Value::Validator(_) = c {
            // The scalar's own position: the one set, else the one being set.
            let b = if self.store.v(v).scalar_pos.is_none() {
                b.at_all(vals)
            } else {
                b
            };
            b.at_all(&self.node_positions(v))
        } else {
            bound_first(b, c, cp, vals)
        }
    }

    fn note_pos(&mut self, v: VertexId, pos: Pos) {
        if !pos.is_none() {
            let vx = self.store.vm(v);
            if !vx.pos.contains(&pos) {
                vx.pos.push(pos);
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
            other => other.scalar_kind(),
        }
    }

    /// Restricts the kind of `v`; reports a conflict and returns false if nothing is left.
    fn meet_kind(&mut self, v: VertexId, k: Kind, val: &Value, pos: Pos) -> bool {
        let old = self.store.v(v).kind;
        // Go's updateNodeType: once the kinds conflicted, later values add no conflict.
        if self.kind_conflicted(v) {
            return false;
        }
        let new = old.meet(k);
        if new.is_bottom() {
            // Go's updateNodeType: reportConflict(n.kindExpr, v, n.kind, k).
            let a = self.describe(v);
            let b = self.fmt_value(val);
            let msg = format!(
                "conflicting values {a} and {b} (mismatched types {} and {})",
                old.name(),
                k.name()
            );
            // The kind may have been restricted by a bound or validator, which is named.
            let mut ps = self.store.v(v).pos.clone();
            ps.extend(self.store.v(v).constraints().iter().map(|(_, p)| *p));
            // The kind expression is the struct or list literal (Go's `Pos(n.kindExpr)`).
            if let Some(e) = self.kind_literal(v) {
                ps.push(self.prog.pos(e));
            }
            ps.push(pos);
            self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
            self.store.vm(v).extra().kind_conflict = true;
            return false;
        }
        self.store.vm(v).kind = new;
        true
    }

    fn kind_conflicted(&self, v: VertexId) -> bool {
        (self.store.v(v).extra.as_ref()).is_some_and(|e| e.kind_conflict)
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
    pub(crate) fn meet_kind_only(&mut self, v: VertexId, k: Kind, lit: Option<ExprId>, pos: Pos) {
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
            let mut ps = self.store.v(v).pos.clone();
            ps.push(pos);
            self.add_err(v, Bottom::eval(msg).at_all(&ps).arc());
            self.store.vm(v).extra().kind_conflict = true;
            return;
        }
        self.store.vm(v).kind = new;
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
        if let Some(s) = vx.scalar.clone() {
            return self.fmt_value(&s);
        }
        if let Some((c, _)) = vx.constraints().first().cloned() {
            return self.fmt_value(&c);
        }
        if vx.is_list || vx.is_struct {
            if let Some(e) = vx.extra.as_ref().and_then(|e| e.literal) {
                return self.fmt_expr(e);
            }
            return if vx.is_list { "list" } else { "struct" }.into();
        }
        vx.kind.name()
    }

    fn add_constraint(&mut self, v: VertexId, c: Value, pos: Pos) {
        // Tighten numeric bounds in the same direction instead of accumulating them.
        let existing = self.store.v(v).constraints().to_vec();
        for (i, (e, _)) in existing.iter().enumerate() {
            if Self::same_constraint(e, &c) {
                return;
            }
            if let (Value::Bound(eo, ev), Value::Bound(co, cv)) = (e, &c)
                && let (Value::Num(en), Value::Num(cn)) = (&**ev, &**cv)
            {
                let lower = |o: BoundOp| matches!(o, BoundOp::Gt | BoundOp::Ge);
                let upper = |o: BoundOp| matches!(o, BoundOp::Lt | BoundOp::Le);
                let o = cn.compare(en);
                let tighter = if lower(*eo) && lower(*co) {
                    Some(o.is_gt() || (o.is_eq() && *co == BoundOp::Gt))
                } else if upper(*eo) && upper(*co) {
                    Some(o.is_lt() || (o.is_eq() && *co == BoundOp::Lt))
                } else {
                    None
                };
                if let Some(t) = tighter {
                    if t {
                        self.store.vm(v).extra().constraints[i] = (c, pos);
                    }
                    return;
                }
            }
        }
        self.store.vm(v).extra().constraints.push((c, pos));
        self.check_bounds(v);
    }

    fn same_constraint(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Validator(x), Value::Validator(y)) => {
                x.func == y.func
                    && x.args.len() == y.args.len()
                    && x.args.iter().zip(&y.args).all(|(p, q)| {
                        p.is_concrete_scalar()
                            && scalar_eq(p, q)
                            && p.scalar_kind() == q.scalar_kind()
                    })
            }
            (Value::Bound(o1, v1), Value::Bound(o2, v2)) => {
                o1 == o2 && scalar_eq(v1, v2) && v1.scalar_kind() == v2.scalar_kind()
            }
            _ => false,
        }
    }

    /// Detects empty numeric ranges. As in Go's `SimplifyBounds`, `>=x & <=x` keeps both
    /// bounds: it is not the concrete `x`.
    fn check_bounds(&mut self, v: VertexId) {
        let cs = self.store.v(v).constraints().to_vec();
        let mut lo: Option<(&Value, BoundOp, Pos)> = None;
        let mut hi: Option<(&Value, BoundOp, Pos)> = None;
        for (c, p) in &cs {
            if let Value::Bound(op, x) = c
                && matches!(**x, Value::Num(..))
            {
                match op {
                    BoundOp::Gt | BoundOp::Ge => lo = Some((x, *op, *p)),
                    BoundOp::Lt | BoundOp::Le => hi = Some((x, *op, *p)),
                    _ => {}
                }
            }
        }
        let (Some((l, lop, lp)), Some((h, hop, hp))) = (lo, hi) else {
            return;
        };
        let (Value::Num(ln), Value::Num(hn)) = (l, h) else {
            return;
        };
        match ln.compare(hn) {
            Ordering::Greater => {}
            Ordering::Equal if lop == BoundOp::Ge && hop == BoundOp::Le => return,
            Ordering::Equal => {}
            Ordering::Less => return,
        }
        let msg = format!(
            "incompatible number bounds {} and {}",
            self.fmt_value(&Value::Bound(hop, Arc::new(h.clone()))),
            self.fmt_value(&Value::Bound(lop, Arc::new(l.clone())))
        );
        self.add_err(v, Bottom::eval(msg).at(lp).at(hp).arc());
    }

    /// Checks a concrete value against a bound or validator.
    pub(crate) fn check_constraint(&mut self, val: &Value, c: &Value) -> Result<(), Bottom> {
        match c {
            Value::Bound(op, b) => {
                if self.bound_holds(*op, val, b)? {
                    Ok(())
                } else {
                    Err(Bottom::eval(format!(
                        "invalid value {} (out of bound {})",
                        self.fmt_value(val),
                        self.fmt_value(c)
                    )))
                }
            }
            Value::Validator(vd) => self.run_validator(vd, val),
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
                let re = re.clone();
                let m = self.regex(&re).map_err(Bottom::eval)?.is_match(s);
                m == (op == BoundOp::Match)
            }
        })
    }

    /// Whether `filter` admits `val` (pattern matching, disjunct tests): their meet is not bottom.
    pub(crate) fn value_admits(&mut self, filter: &Value, val: &Value) -> bool {
        match filter {
            Value::Top => true,
            Value::Bottom(_) => false,
            Value::Basic(k) => val.scalar_kind().leq(*k),
            Value::Bound(..) | Value::Validator(_) => {
                self.constraint_kind(filter).overlaps(val.scalar_kind())
                    && self.check_constraint(val, filter).is_ok()
            }
            Value::Vertex(w) => {
                let w = *w;
                self.expand(w);
                let w = self.store.deref(w);
                let x = self.store.v(w);
                if x.is_disjunction {
                    let ds: Vec<Value> = x.disjuncts().iter().map(|d| d.value.clone()).collect();
                    return ds.iter().any(|d| self.value_admits(d, val));
                }
                if x.err.is_some() || x.is_struct || x.is_list {
                    return false;
                }
                if let Some(s) = x.scalar.clone() {
                    return self.value_admits(&s, val);
                }
                if !val.scalar_kind().leq(x.kind) {
                    return false;
                }
                let cs = x.constraints().to_vec();
                cs.iter().all(|(c, _)| self.value_admits(c, val))
            }
            concrete => scalar_eq(concrete, val) && concrete.scalar_kind() == val.scalar_kind(),
        }
    }
}

/// Go reports a failed bound at the bound first (its primary position), then the value.
fn bound_first(b: Bottom, c: &Value, cp: crate::ir::Pos, rest: &[crate::ir::Pos]) -> Bottom {
    let b = b.at(cp).at_all(rest);
    if matches!(c, Value::Bound(..)) {
        b.primary()
    } else {
        b
    }
}
