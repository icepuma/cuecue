//! Binary operators, equality and slicing.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::engine::Engine;
use crate::error::Bottom;
use crate::ir::{ArcType, BinOp, BoundOp, ExprId, Pos};
use crate::label::Label;
use crate::store::EnvId;
use crate::value::Value;

impl Engine {
    /// Evaluates the binary expression `x op y` at `src`.
    pub(crate) fn binary(
        &mut self,
        op: BinOp,
        x: ExprId,
        y: ExprId,
        env: EnvId,
        src: Pos,
    ) -> Value {
        // `x == _|_` / `x != _|_`: whether `x` is an error (an existence test).
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let is_bot = |e: ExprId| matches!(self.prog.ir(e), crate::ir::Ir::Bottom(_));
            let other = match (is_bot(x), is_bot(y)) {
                (false, true) => Some(x),
                (true, false) => Some(y),
                _ => None,
            };
            if let Some(o) = other {
                let v = self.eval_expr(o, env);
                let err = match &v {
                    Value::Bottom(_) => true,
                    Value::Vertex(w) => {
                        self.expand(*w);
                        let w = self.store.deref(*w);
                        self.store.v(w).err.is_some()
                    }
                    _ => false,
                };
                return Value::Bool(err == (op == BinOp::Eq));
            }
        }
        let xv = self.eval_expr(x, env);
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
        let yv = self.eval_expr(y, env);
        self.binop(op, &xv, &yv, (x, y, env, src))
    }

    /// Applies `op` to the values of the operand expressions of `site` (operands, their
    /// environment and the operation's position).
    fn binop(
        &mut self,
        op: BinOp,
        xv: &Value,
        yv: &Value,
        site: (ExprId, ExprId, EnvId, Pos),
    ) -> Value {
        let a = self.concrete(xv);
        let b = self.concrete(yv);
        if let Value::Bottom(_) = a {
            return a;
        }
        if let Value::Bottom(_) = b {
            return b;
        }
        // Go's `OpContext.concrete`: an operand that is an unresolved disjunction is reported
        // as such (after a value error of the other operand), both if both are.
        let mut unresolved: Vec<Bottom> = Vec::new();
        for v in [&a, &b] {
            if let Value::Vertex(w) = v
                && self.store.v(self.store.deref(*w)).is_disjunction
            {
                let k = self.kind_of(v);
                let s = self.fmt_value(v);
                unresolved.push(Bottom::incomplete(format!(
                    "unresolved disjunction {s} (type {})",
                    k.name()
                )));
            }
        }
        if !unresolved.is_empty() {
            for v in [&a, &b] {
                let disj = matches!(v, Value::Vertex(w)
                    if self.store.v(self.store.deref(*w)).is_disjunction);
                if !disj && !v.is_concrete_scalar() && !self.is_concrete_deep(v) {
                    return self.incomplete_operand(op, v);
                }
            }
            let mut first = unresolved.remove(0);
            first.children = unresolved.into_iter().map(Bottom::arc).collect();
            return Value::bottom(first);
        }
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            // Equality is defined on all concrete values.
            for v in [&a, &b] {
                if !self.is_concrete_deep(v) && !matches!(v, Value::Null) {
                    return self.incomplete_operand(op, v);
                }
            }
            let eq = self.values_equal(&a, &b);
            return Value::Bool(eq == (op == BinOp::Eq));
        }
        for v in [&a, &b] {
            if !v.is_concrete_scalar() && !self.is_concrete_deep(v) {
                return self.incomplete_operand(op, v);
            }
        }
        let r = match (op, &a, &b) {
            (BinOp::Add, Value::Num(x), Value::Num(y)) => return num(x.add(y)),
            (BinOp::Sub, Value::Num(x), Value::Num(y)) => return num(x.sub(y)),
            (BinOp::Mul, Value::Num(x), Value::Num(y)) => return num(x.mul(y)),
            (BinOp::Div, Value::Num(x), Value::Num(y)) => {
                if y.value().is_zero() {
                    return Value::bottom(Bottom::eval("failed arithmetic: division by zero"));
                }
                return num(x.quo(y));
            }
            (BinOp::Add, Value::Str(x), Value::Str(y)) => {
                Some(Value::Str(Arc::from(format!("{x}{y}").as_str())))
            }
            (BinOp::Add, Value::Bytes(x), Value::Bytes(y)) => {
                let mut v = x.to_vec();
                v.extend_from_slice(y);
                Some(Value::Bytes(Arc::from(v.as_slice())))
            }
            (BinOp::Mul, Value::Str(s), Value::Num(n))
            | (BinOp::Mul, Value::Num(n), Value::Str(s))
                if n.is_int() =>
            {
                let k = crate::num::to_i64(n).filter(|&k| k >= 0).unwrap_or(0);
                Some(Value::Str(Arc::from(
                    s.repeat(usize::try_from(k).unwrap_or(0)).as_str(),
                )))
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
            (BinOp::Match | BinOp::NotMatch, Value::Str(_), Value::Str(_)) => {
                let bop = if op == BinOp::Match {
                    BoundOp::Match
                } else {
                    BoundOp::NotMatch
                };
                return match self.bound_holds(bop, &a, &b) {
                    Ok(m) => Value::Bool(m),
                    Err(e) => Value::bottom(e),
                };
            }
            _ => None,
        };
        if let Some(v) = r {
            return v;
        }
        // Go names the operands, so the error is at them too, after the operation.
        let (x, y, env, src) = site;
        let (sa, sb) = (self.fmt_value(&a), self.fmt_value(&b));
        let (ka, kb) = (self.kind_of(&a), self.kind_of(&b));
        let mut ps = self.value_positions(x, env, xv);
        ps.extend(self.value_positions(y, env, yv));
        let msg = format!(
            "invalid operands {sa} and {sb} to '{}' (type {} and {})",
            op.token(),
            ka.name(),
            kb.name()
        );
        Value::bottom(Bottom::eval(msg).at(src).primary().at_all(&ps))
    }

    fn incomplete_operand(&mut self, op: BinOp, v: &Value) -> Value {
        let s = self.fmt_value(v);
        Value::bottom(Bottom::incomplete(format!(
            "non-concrete value {s} in operand to {}",
            op.token()
        )))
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
    pub(crate) fn data_arcs(
        &mut self,
        v: crate::store::VertexId,
    ) -> Vec<(Label, crate::store::VertexId)> {
        self.expand(v);
        let v = self.store.deref(v);
        let arcs = self.store.v(v).arcs.clone();
        arcs.into_iter()
            .filter_map(|a| {
                let ax = self.store.v(a);
                (ax.label.is_data() && ax.arc_type == ArcType::Member).then_some((ax.label, a))
            })
            .collect()
    }

    pub(crate) fn slice(
        &mut self,
        x: ExprId,
        lo: Option<ExprId>,
        hi: Option<ExprId>,
        env: EnvId,
    ) -> Value {
        let xv = self.eval_expr(x, env);
        let xv = self.concrete(&xv);
        let idx = |e: Option<ExprId>, this: &mut Engine| -> Result<Option<i64>, Value> {
            let Some(e) = e else { return Ok(None) };
            let v = this.eval_expr(e, env);
            match this.concrete(&v) {
                Value::Num(n) if n.is_int() => Ok(crate::num::to_i64(&n)),
                b @ Value::Bottom(_) => Err(b),
                other => {
                    let s = this.fmt_value(&other);
                    Err(Value::bottom(Bottom::eval(format!(
                        "invalid slice index {s}"
                    ))))
                }
            }
        };
        let lo = match idx(lo, self) {
            Ok(v) => v,
            Err(b) => return b,
        };
        let hi = match idx(hi, self) {
            Ok(v) => v,
            Err(b) => return b,
        };
        let bounds = |len: usize| -> Result<(usize, usize), Value> {
            let l = lo.unwrap_or(0);
            let h = hi.unwrap_or(i64::try_from(len).unwrap_or(i64::MAX));
            if l < 0 || h < l || usize::try_from(h).unwrap_or(usize::MAX) > len {
                return Err(Value::bottom(Bottom::eval(format!(
                    "invalid slice index: {l} > {h}"
                ))));
            }
            Ok((
                usize::try_from(l).unwrap_or(0),
                usize::try_from(h).unwrap_or(0),
            ))
        };
        match &xv {
            Value::Str(s) => {
                let b = s.as_bytes();
                match bounds(b.len()) {
                    Ok((l, h)) => Value::str(&String::from_utf8_lossy(&b[l..h])),
                    Err(e) => e,
                }
            }
            Value::Bytes(b) => match bounds(b.len()) {
                Ok((l, h)) => Value::Bytes(Arc::from(&b[l..h])),
                Err(e) => e,
            },
            Value::Vertex(_) => match self.list_elems(&xv) {
                Some(elems) => match bounds(elems.len()) {
                    Ok((l, h)) => {
                        let vals = elems[l..h].iter().map(|&e| Value::Vertex(e)).collect();
                        self.make_list(vals)
                    }
                    Err(e) => e,
                },
                None => Value::bottom(Bottom::eval("cannot slice non-list")),
            },
            b @ Value::Bottom(_) => b.clone(),
            other => {
                let s = self.fmt_value(other);
                Value::bottom(Bottom::eval(format!("cannot slice {s}")))
            }
        }
    }
}

fn num(r: Result<crate::num::Num, crate::num::NumError>) -> Value {
    match r {
        Ok(n) => Value::Num(n),
        Err(e) => Value::bottom(Bottom::eval(format!("failed arithmetic: {e}"))),
    }
}
