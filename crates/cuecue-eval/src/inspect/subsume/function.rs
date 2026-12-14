//! Structural function subsumption (Go's internal/core/subsume/function.go).

use super::{Runtime, Sub};
use crate::builtin::Func;
use crate::ir::{ArcType, ExprId, FuncLit};
use crate::kind::Kind;
use crate::store::{EnvId, VertexId};
use crate::value::{FuncType, FuncValue, Value, equal_args};

impl Runtime {
    pub(super) fn function_subsumes(&mut self, a: VertexId, b: VertexId, s: &mut Sub) -> bool {
        match (self.eng.value_of(a), self.eng.value_of(b)) {
            (Value::Fn(x), Value::Fn(y)) => {
                if self.eng.is_func_type(&x) {
                    // Partial application changes the callable signature.
                    return (self.eng.is_func_type(&y) || !y.is_partial())
                        && x.signatures().all(|t| self.func_signature(t, &y, s));
                }
                // A function admits its own tightenings. Bound arguments
                // are indexed by the parameters of the head implementation.
                !self.eng.is_func_type(&y)
                    && equal_args(&x.args, &y.args)
                    && (!(x.is_partial() || y.is_partial()) || self.eng.same_func(x.head, y.head))
                    && x.signatures().all(|t| self.eng.has_func(&y, t))
            }
            (Value::Fn(x), Value::Func(id, types)) if self.eng.is_func_type(&x) => {
                let registry = self.eng.registry.clone();
                let Some(f) = registry.func(id) else {
                    return false;
                };
                let types = types.as_deref().map_or(&[][..], Vec::as_slice);
                x.signatures()
                    .all(|t| self.builtin_signature(t, f, types, s))
            }
            (Value::Func(i, x), Value::Func(j, y)) => {
                i == j
                    && x.as_deref().is_none_or(|ts| {
                        ts.iter()
                            .all(|t| y.as_deref().is_some_and(|ys| ys.contains(t)))
                    })
            }
            (Value::Basic(Kind::FUNC), _) => true,
            _ => false,
        }
    }

    fn func_signature(&mut self, t: FuncType, b: &FuncValue, s: &mut Sub) -> bool {
        if b.types.contains(&t) || (t.lit == b.head.lit && self.eng.env_equal(t.env, b.head.env)) {
            return true;
        }

        let signature = self.eng.func_lit(t);
        let is_type = self.eng.is_func_type(b);
        if !self.signature_head(&signature, t.env, b.head, &b.types, s) {
            return false;
        }
        // Unification may choose any constituent of a composite type as
        // its head. Check each without changing the order of the rest.
        if is_type && !b.types.is_empty() {
            let mut rest = b.types.clone();
            let mut head = b.head;
            for i in 0..rest.len() {
                std::mem::swap(&mut head, &mut rest[i]);
                if !self.signature_head(&signature, t.env, head, &rest, s) {
                    return false;
                }
            }
        }
        // A single closed constituent closes the type. Every extra
        // parameter must be omittable in its own declaration.
        signature.open
            || (!(is_type && b.signatures().all(|u| self.eng.func_lit(u).open))
                && b.signatures().all(|u| {
                    self.eng
                        .extra_func_param(&signature, &self.eng.func_lit(u), &[])
                        .is_none()
                }))
    }

    fn signature_head(
        &mut self,
        signature: &FuncLit,
        env: EnvId,
        head: FuncType,
        types: &[FuncType],
        s: &mut Sub,
    ) -> bool {
        let candidate = self.eng.func_lit(head);
        let matches = self.eng.match_params_to_value(signature, &candidate, types);
        let (labels, _) = self.eng.func_param_labels(&candidate, types);
        for (p, slot) in signature.params.iter().zip(matches) {
            let Some(j) = slot else {
                if p.arc == ArcType::Optional || p.default.is_some() {
                    continue;
                }
                return false;
            };
            if p.positional
                && let Some(l) = p.label
                && labels.get(&l) != Some(&Some(j))
            {
                return false;
            }
            let arc = self.eng.func_param_arc_type(&candidate, types, j);
            if p.arc < arc
                || (p.default.is_some()
                    && arc != ArcType::Optional
                    && !self.eng.func_param_has_default(&candidate, types, j))
            {
                return false;
            }
            if !self.func_constraint(env, p.value, head.env, candidate.params[j].value, s) {
                return false;
            }
        }
        self.func_constraint(env, signature.ret, head.env, candidate.ret, s)
    }

    fn builtin_signature(
        &mut self,
        t: FuncType,
        f: &Func,
        types: &[FuncType],
        s: &mut Sub,
    ) -> bool {
        if types.contains(&t) {
            return true;
        }
        let signature = self.eng.func_lit(t);
        if self
            .eng
            .check_builtin_tightening(&signature, f, types)
            .is_err()
        {
            return false;
        }
        let (matches, labels) = self.eng.builtin_slots(&signature, f.params.len(), types);
        for (p, slot) in signature.params.iter().zip(matches) {
            let Some(j) = slot else {
                if p.arc == ArcType::Optional {
                    continue;
                }
                return false;
            };
            if p.positional
                && let Some(l) = p.label
                && labels.get(&l) != Some(&Some(j))
            {
                return false;
            }
            let Some(expr) = p.value else { continue };
            let raw = self.eng.param_value(f, j);
            // Any one enforced factor can prove the requested constraint.
            if !self.accepts_builtin_value(t.env, expr, raw, s)
                && !types.iter().any(|&u| {
                    let lit = self.eng.func_lit(u);
                    let slots = self.eng.match_builtin_params(&lit, f.params.len(), types);
                    lit.params.iter().zip(slots).any(|(q, slot)| {
                        slot == Some(j)
                            && q.value.is_some()
                            && self.func_constraint(t.env, Some(expr), u.env, q.value, s)
                    })
                })
            {
                return false;
            }
        }
        let Some(ret) = signature.ret else {
            return true;
        };
        f.result == Kind::BOTTOM
            || self.accepts_builtin_value(t.env, ret, Value::Basic(f.result), s)
            || types.iter().any(|&u| {
                let result = self.eng.func_lit(u).ret;
                result.is_some() && self.func_constraint(t.env, Some(ret), u.env, result, s)
            })
    }

    // Go evaluates each constraint in its closure environment. A missing
    // constraint is top. A failed evaluation cannot prove subsumption.
    fn func_constraint(
        &mut self,
        env: EnvId,
        expr: Option<ExprId>,
        other_env: EnvId,
        other: Option<ExprId>,
        s: &mut Sub,
    ) -> bool {
        let Some(expr) = expr else { return true };
        let left = self.eng.eval_operand(expr, env);
        if matches!(left, Value::Top) {
            return true;
        }
        let right = other.map_or(Value::Top, |e| self.eng.eval_operand(e, other_env));
        self.signature_values(left, right, s)
    }

    fn accepts_builtin_value(
        &mut self,
        env: EnvId,
        expr: ExprId,
        right: Value,
        s: &mut Sub,
    ) -> bool {
        let left = self.eng.eval_operand(expr, env);
        self.signature_values(left, right, s)
    }

    fn signature_values(&mut self, left: Value, right: Value, s: &mut Sub) -> bool {
        if matches!(left, Value::Bottom(_)) || matches!(right, Value::Bottom(_)) {
            return false;
        }
        // A pair of declared kinds needs no temporary vertices.
        if let (Value::Basic(x), Value::Basic(y)) = (&left, &right) {
            return y.leq(*x);
        }
        let a = self.eng.value_vertex(left);
        let b = self.eng.value_vertex(right);
        crate::engine::grow_stack(|| self.subsumes_at(a, b, s))
    }
}
