//! Entitlement of function arguments (experiment `functions`): Go's `checkEntitlement`
//! and the helpers finding the signatures constraining a parameter
//! (internal/core/adt/funcsig.go). A bodyless signature constraining a parameter entitles the
//! callee to call the supplied function with every value the signature admits.

use std::sync::Arc;

use crate::engine::Engine;
use crate::engine::funcsig::{fail, func_param_name};
use crate::error::Bottom;
use crate::ir::{Decl, ExprId, FuncLit, Ir, ListElem};
use crate::store::EnvId;
use crate::value::{FuncType, FuncValue, Value};

impl Engine {
    /// Go's `checkEntitlement`: the function supplied as `arg` for parameter `i` of a call
    /// to `x` permits every call the bodyless signatures constraining the parameter entitle
    /// the callee to.
    pub(crate) fn check_entitlement(
        &mut self,
        x: &FuncValue,
        i: usize,
        arg: ExprId,
        arg_env: EnvId,
    ) -> Result<(), Arc<Bottom>> {
        let sigs = self.param_signatures(x, i);
        if sigs.is_empty() {
            return Ok(());
        }
        let lit = self.func_lit(x.head);
        let name = func_param_name(&self.int, i, &lit.params[i]);
        let v = self.supplied_func(arg_env, arg);
        self.check_supplied_entitlement(&sigs, v, &name)
    }

    /// Go's `checkDefaultEntitlement`.
    pub(crate) fn check_default_entitlement(
        &mut self,
        x: &FuncValue,
        i: usize,
    ) -> Result<(), Arc<Bottom>> {
        let lit = self.func_lit(x.head);
        if let Some(d) = lit.params[i].default {
            self.check_entitlement(x, i, d, x.head.env)?;
        }
        for &t in &x.types {
            let tl = self.func_lit(t);
            for (m, j) in self
                .match_params_to_value(&tl, &lit, &x.types)
                .into_iter()
                .enumerate()
            {
                if j == Some(i)
                    && let Some(d) = tl.params[m].default
                {
                    self.check_entitlement(x, i, d, t.env)?;
                }
            }
        }
        Ok(())
    }

    /// Go's `checkSuppliedEntitlement`.
    pub(crate) fn check_supplied_entitlement(
        &mut self,
        sigs: &[FuncType],
        v: Option<Value>,
        name: &str,
    ) -> Result<(), Arc<Bottom>> {
        // The value's clauses, the types its parameters are labeled by, and its parameter
        // count if it is a builtin (whose parameters are matched by `matchBuiltinParamsWith`).
        let (clauses, types, vl, builtin) = match v {
            Some(Value::Fn(v)) => {
                let vl = self.func_lit(v.head);
                if v.is_partial() {
                    return Ok(());
                }
                let mut clauses = v.types.clone();
                if vl.body.is_none() {
                    clauses.insert(0, v.head);
                }
                let mut types = v.types.clone();
                types.extend_from_slice(sigs);
                (clauses, types, Some(vl), None)
            }
            Some(Value::Func(f, ts)) => {
                let Some(n) = self.registry.func(f).map(|f| f.params.len()) else {
                    return Ok(());
                };
                let clauses = ts.as_deref().cloned().unwrap_or_default();
                let mut types = clauses.clone();
                types.extend_from_slice(sigs);
                (clauses, types, None, Some(n))
            }
            _ => return Ok(()),
        };
        let matches = |eng: &mut Engine, x: &FuncLit| match (&vl, builtin) {
            (Some(vl), _) => eng.match_params_to_value(x, vl, &types),
            (None, n) => eng.match_builtin_params(x, n.unwrap_or(0), &types),
        };
        for &s in sigs {
            let sl = self.func_lit(s);
            let ms = matches(self, &sl);
            for &t in &clauses {
                let tl = self.func_lit(t);
                if tl.body.is_some() {
                    continue;
                }
                let mt = matches(self, &tl);
                for (k, j) in ms.iter().enumerate() {
                    let Some(j) = j else { continue };
                    for (m, jt) in mt.iter().enumerate() {
                        if jt.as_ref() != Some(j) {
                            continue;
                        }
                        let (sp, tp) = (&sl.params[k], &tl.params[m]);
                        if self.has_call(sp.value) || self.has_call(tp.value) {
                            continue;
                        }
                        if !self.covers(t.env, tp.value, s.env, sp.value) {
                            let msg = format!(
                                "parameter {} of the function supplied for parameter {name} permits only {}, but parameter {name} permits {}",
                                func_param_name(&self.int, m, tp),
                                self.constraint_string(tp.value),
                                self.constraint_string(sp.value)
                            );
                            return fail(self.admission_err(t.lit, Some(s.lit), msg));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Go's `paramSignatures`: the bodyless signatures constraining parameter `i` of `x`.
    fn param_signatures(&mut self, x: &FuncValue, i: usize) -> Vec<FuncType> {
        let lit = self.func_lit(x.head);
        let mut sigs = self.func_type_constraints(x.head.env, lit.params[i].value);
        for &t in &x.types {
            let tl = self.func_lit(t);
            for (m, j) in self
                .match_params_to_value(&tl, &lit, &x.types)
                .into_iter()
                .enumerate()
            {
                if j == Some(i) {
                    let more = self.func_type_constraints(t.env, tl.params[m].value);
                    sigs.extend(more);
                }
            }
        }
        sigs
    }

    /// Go's `funcTypeConstraints`.
    pub(crate) fn func_type_constraints(&mut self, env: EnvId, x: Option<ExprId>) -> Vec<FuncType> {
        let Some(x) = x else { return Vec::new() };
        match self.prog.ir(x).clone() {
            Ir::Func(f) if f.body.is_none() => vec![FuncType { lit: x, env }],
            Ir::Unify(a, b) => {
                let mut v = self.func_type_constraints(env, Some(a));
                v.extend(self.func_type_constraints(env, Some(b)));
                v
            }
            _ if self.is_resolver(x) && self.call_free(x) => {
                let Some(Value::Fn(f)) = self.resolved_func(env, x) else {
                    return Vec::new();
                };
                let mut sigs = Vec::new();
                if self.func_lit(f.head).body.is_none() {
                    sigs.push(f.head);
                }
                for &t in &f.types {
                    if self.func_lit(t).body.is_none() {
                        sigs.push(t);
                    }
                }
                sigs
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn is_resolver(&self, x: ExprId) -> bool {
        matches!(
            self.prog.ir(x),
            Ir::FieldRef { .. }
                | Ir::LabelRef { .. }
                | Ir::LetRef { .. }
                | Ir::Import(_)
                | Ir::ValueRef { .. }
                | Ir::Selector { .. }
                | Ir::Index { .. }
        )
    }

    /// Go's `callFree`.
    fn call_free(&self, x: ExprId) -> bool {
        match self.prog.ir(x) {
            Ir::FieldRef { .. }
            | Ir::LabelRef { .. }
            | Ir::LetRef { .. }
            | Ir::Import(_)
            | Ir::ValueRef { .. }
            | Ir::Num(_)
            | Ir::Str(_) => true,
            Ir::Selector { x, .. } => self.call_free(*x),
            Ir::Index { x, index } => self.call_free(*x) && self.call_free(*index),
            _ => false,
        }
    }

    /// Go's `hasCall`.
    fn has_call(&self, x: Option<ExprId>) -> bool {
        !x.is_none_or(|x| self.call_free_expr(x))
    }

    /// Go's `callFreeExpr`.
    fn call_free_expr(&self, x: ExprId) -> bool {
        let all = |xs: &[ExprId]| xs.iter().all(|&e| self.call_free_expr(e));
        let opt = |x: Option<ExprId>| x.is_none_or(|e| self.call_free_expr(e));
        match self.prog.ir(x) {
            Ir::Basic(_)
            | Ir::Top
            | Ir::Null
            | Ir::Bool(_)
            | Ir::Num(_)
            | Ir::Str(_)
            | Ir::Bytes(_) => true,
            _ if self.is_resolver(x) => self.call_free(x),
            Ir::Bound { x, .. } | Ir::Unary { x, .. } => self.call_free_expr(*x),
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) => all(&[*x, *y]),
            Ir::Interpolation { exprs, .. } => all(exprs),
            Ir::Disjunction { elems, .. } => elems.iter().all(|(e, _)| self.call_free_expr(*e)),
            Ir::Func(f) => f.params.iter().all(|p| opt(p.value) && opt(p.default)) && opt(f.ret),
            Ir::Struct(id) => {
                self.prog.strukt(*id).decls.iter().all(|d| match d {
                    Decl::Field { value, .. } | Decl::Embed(value) => self.call_free_expr(*value),
                    Decl::Dynamic { key, value, .. }
                    | Decl::Pattern {
                        filter: key, value, ..
                    } => all(&[*key, *value]),
                    Decl::Ellipsis => true,
                    Decl::Comprehension(_) => false,
                }) && self
                    .prog
                    .struct_lets(*id)
                    .iter()
                    .all(|&(_, l)| self.call_free_expr(self.prog.let_expr(l)))
            }
            Ir::List { elems, rest, .. } => {
                elems.iter().all(|e| match e {
                    ListElem::Vertex(_) => true,
                    ListElem::Expr(e) => self.call_free_expr(*e),
                    ListElem::Comprehension(_) => false,
                }) && opt(rest.flatten())
            }
            _ => false,
        }
    }

    /// Go's `suppliedFunc`.
    fn supplied_func(&mut self, env: EnvId, arg: ExprId) -> Option<Value> {
        if let Ir::Func(_) = self.prog.ir(arg) {
            return Some(Value::Fn(Arc::new(FuncValue {
                head: FuncType { lit: arg, env },
                types: Vec::new(),
                args: Vec::new(),
                born: Vec::new(),
            })));
        }
        if self.is_resolver(arg) && self.call_free(arg) {
            return self.resolved_func(env, arg);
        }
        None
    }

    /// Go's `resolvedFunc`.
    fn resolved_func(&mut self, env: EnvId, x: ExprId) -> Option<Value> {
        let w = self.resolve(x, env).ok()??;
        let v = self.value_of(w);
        matches!(v, Value::Fn(_) | Value::Func(..)).then_some(v)
    }
}
