//! Calling builtins and running validators.

use std::sync::Arc;

use super::expr::{CallOrigin, ReadMode};
use crate::builtin::{ArgumentForm, ArgumentOrigin, Call, Func, FuncId};
use crate::engine::Engine;
use crate::engine::builtinsig::{param_default, param_kind};
use crate::engine::funcsig::func_param_name;
use crate::error::{Bottom, ErrCode};
use crate::ir::{ExprId, Ir, Pos};
use crate::kind::Kind;
use crate::store::{CallPart, CloseCtx, ConjExpr, Conjunct, Disjunct, EnvId, VertexId};
use crate::value::{FuncType, Validator, Value};

impl Engine {
    /// Go's getValidators returns a sole check directly, unless a
    /// narrower kind is also needed to describe the value.
    pub(super) fn sole_check(&self, w: VertexId) -> Option<&Value> {
        let x = self.store.v(w);
        match x.constraints() {
            [(check, _)] if x.kind == self.constraint_kind(check) => Some(check),
            _ => None,
        }
    }

    pub(crate) fn unwrap_validator(&self, value: Value) -> Value {
        if let Value::Vertex(w) = value {
            let x = self.store.v(w);
            if !x.is_struct
                && !x.is_list
                && !x.is_disjunction
                && let Some(check @ Value::Validator(_)) = self.sole_check(w)
            {
                return check.clone();
            }
        }
        value
    }

    /// Evaluates the call `call`, `func(args)`, at `src`.
    pub(super) fn call(
        &mut self,
        call: ExprId,
        func: ExprId,
        args: &[ExprId],
        env: EnvId,
        src: Pos,
        (called, source, recorded): (&mut Option<CallOrigin>, &mut Option<VertexId>, &mut bool),
    ) -> Value {
        // Errors resolving the callee and checking arguments enter c.errs.
        // The implementation itself returns a result to evalStateCI.
        *recorded = true;
        let fv = self.eval_expr(func, env);
        let (partial, labels) = match self.prog.ir(call) {
            Ir::Call {
                partial, labels, ..
            } => (*partial, labels.clone()),
            _ => (false, Vec::new()),
        };
        let labeled = labels.iter().any(Option::is_some);
        // Go's `unresolvedDisjunction`: it is not known which disjunct to call; further
        // unification may still resolve it.
        if let Value::Vertex(w) = fv {
            let w = self.store.deref(w);
            if self.store.v(w).is_disjunction && self.default_vertex(w).is_none() {
                let s = self.fmt_expr(func);
                let d = self.fmt_value(&Value::Vertex(w));
                let k = self.kind_of(&Value::Vertex(w));
                return Value::bottom(
                    Bottom::incomplete(format!(
                        "cannot call {s}: unresolved disjunction {d} (type {})",
                        k.name()
                    ))
                    .at(self.prog.pos(func))
                    .primary(),
                );
            }
        }
        let callee = self.concrete(&fv);
        let callee = self.unwrap_validator(callee);
        let f = match callee {
            Value::Fn(fv) => return self.call_fn(&fv, call, env, src),
            Value::Func(..) if partial => {
                let s = self.fmt_expr(func);
                return Value::bottom(
                    Bottom::eval(format!(
                        "partial application of builtin {s} is not supported"
                    ))
                    .primary(),
                );
            }
            Value::Func(f, types) => (f, types.as_deref().cloned().unwrap_or_default()),
            Value::Validator(vd) => {
                if labeled {
                    let s = self.fmt_expr(func);
                    return Value::bottom(
                        Bottom::eval(format!(
                            "labeled arguments are not supported for validator {s}"
                        ))
                        .at(src)
                        .primary_if_placed(),
                    );
                }
                if partial {
                    let s = self.fmt_expr(func);
                    return Value::bottom(Bottom::eval(format!(
                        "partial application of builtin {s} is not supported"
                    )));
                }
                if !vd.src.is_none() {
                    let s = self.fmt_expr(func);
                    return Value::bottom(
                        Bottom::eval(format!("cannot call previously called validator {s}"))
                            .at(src)
                            .primary_if_placed(),
                    );
                }
                (vd.func, Vec::new())
            }
            // CallExpr returns the failed callee. processExpr inserts
            // that value as well as recording the evaluation failure.
            Value::Bottom(b) if !b.is_incomplete() => return Value::Bottom(b.combined_with_self()),
            b @ Value::Bottom(_) => return b,
            other => {
                // Go names the callee expression and the kind of its value; a value that
                // may still become a function (`_`) is incomplete.
                let s = self.fmt_expr(func);
                let k = self.kind_of(&other);
                let b = if k.overlaps(Kind::FUNC) {
                    Bottom::incomplete(format!(
                        "cannot call non-concrete value {s} (type {})",
                        k.name()
                    ))
                    .at(self.prog.pos(func))
                    .primary()
                } else {
                    Bottom::eval(format!("cannot call non-function {s} (type {})", k.name()))
                        .at(src)
                        .primary_if_placed()
                        .at(self.prog.pos(func))
                };
                return Value::bottom(b);
            }
        };
        let (f, types) = f;
        *called = Some(CallOrigin {
            func: f,
            expr: call,
        });
        let bound;
        let args = if labeled {
            let Some(fx) = self.registry.func(f).cloned() else {
                return Value::bottom(Bottom::eval("unknown builtin"));
            };
            // The legacy validator-constructor form leaves the first slot for the value
            // validated later; no attached type describes its arguments.
            if is_validator(&fx, args.len()) {
                let s = self.fmt_expr(func);
                return Value::bottom(
                    Bottom::eval(format!(
                        "labeled arguments are not supported for validator constructor {s}"
                    ))
                    .at(src)
                    .primary_if_placed(),
                );
            }
            match self.bind_builtin_args(&fx, &types, args, &labels) {
                Ok(a) => {
                    bound = a;
                    &bound[..]
                }
                Err(b) => return Value::bottom(b.at(src).primary_if_placed()),
            }
        } else {
            args
        };
        // Go's error builtin reads its interpolation before normal argument
        // evaluation, so a failed part cannot replace the custom message.
        if let [arg] = args
            && matches!(self.prog.ir(*arg), Ir::Interpolation { .. })
            && self.registry.lookup("", "error") == Some(f)
        {
            *recorded = false;
            return self.interpolate(*arg, env, Some(src));
        }
        let mut origins = vec![ArgumentOrigin::default(); args.len()];
        let closing = args.len() == 1
            && self.registry.lookup("", "close") == Some(f)
            && self.closed_literal(call).is_none();
        let mode = if closing {
            ReadMode::ClosedArgument
        } else if self.registry.lookup("", "matchIf") == Some(f) && args.len() == 3 {
            ReadMode::Schema
        } else if self.registry.func(f).is_some_and(|f| !f.raw) {
            ReadMode::FieldSet
        } else {
            ReadMode::Value
        };
        let mut vals = Vec::with_capacity(args.len());
        let mut missing = None;
        for (i, &arg) in args.iter().enumerate() {
            let mut inner = None;
            let mut value = self.eval_argument(arg, env, mode, &mut inner, &mut origins[i].source);
            // NonConcrete arguments use evalState. A failed inline
            // composite remains a vertex until Builtin.call reads it.
            // A resolver failure is already an error of the argument.
            if let Value::Bottom(b) = &value
                && b.code == ErrCode::Incomplete
                && matches!(mode, ReadMode::Value | ReadMode::Schema)
                && self.registry.lookup("", "error") != Some(f)
                && self.closing_call(call).is_none()
                && matches!(
                    self.prog.ir(arg),
                    Ir::List { .. } | Ir::Struct(_) | Ir::Unify(..)
                )
                && let Some(w) = origins[i].source
            {
                value = Value::Vertex(w);
            }
            // Go's value unwraps the operand before calling the builtin.
            // A singleton or can return an element with no base value yet.
            // Raw schema reads keep this vertex intact.
            origins[i].form = self.argument_form(inner, &value);
            if origins[i].form == ArgumentForm::Element
                && (matches!(mode, ReadMode::ClosedArgument | ReadMode::FieldSet)
                    || self.registry.lookup("", "__closeAll") == Some(f)
                    || self.registry.lookup("", "__reclose") == Some(f))
            {
                let name = self.fmt_expr(func);
                let pos = if matches!(self.prog.ir(func), Ir::Builtin(_)) {
                    Pos::NONE
                } else {
                    self.prog.pos(func)
                };
                let mut err =
                    Bottom::eval(format!("argument {i} to function {name} is incomplete"))
                        .at(pos)
                        .primary();
                // Assertf records the current path even when a predeclared
                // builtin has no source of its own.
                err.path = self.parked.last().map(|ctx| self.err_path(ctx.v));
                let err = err.arc();
                missing = Some(match missing {
                    None => err,
                    Some(prev) => crate::error::combine(prev, err),
                });
                continue;
            }
            if closing {
                *source = origins[i].source;
                // Go's and returns a conjunction, not a vertex. There is no
                // struct to close until the caller unifies those terms.
                if origins[i].form == ArgumentForm::Conjunction {
                    // A conjunction of already evaluated terms can have
                    // bottom kind, which fails even close's top parameter.
                    let Some(close) = self.registry.func(f).cloned() else {
                        return Value::bottom(Bottom::eval("unknown builtin"));
                    };
                    *called = inner;
                    return self
                        .check_arg(&close, i, &value, origins[i], Some((arg, env)), Some(src))
                        .unwrap_or_else(|(err, _)| err);
                }
                // A scalar keeps the innermost operand's source, including
                // through a call whose callee is an alias of close.
                let origin = inner.filter(|c| c.func == f).map_or(arg, |c| c.expr);
                *called = Some(CallOrigin {
                    func: f,
                    expr: origin,
                });
                if let Value::Vertex(w) = value
                    && matches!(self.prog.ir(arg), Ir::Call { .. })
                {
                    // A singleton or supplies its element directly. Keep
                    // the element when extracting its scalar for close.
                    *source = Some(w);
                    value = self.value_of(w);
                }
            }
            // or reads a raw argument. Top has no scalar position, so
            // retain its declarations unless a call returned top itself.
            if matches!(value, Value::Top)
                && inner.is_none()
                && self.registry.lookup("", "or") == Some(f)
                && let Some(w) = origins[i].source
            {
                value = Value::Vertex(self.store.deref(w));
            }
            let origin = &mut origins[i];
            if origin.form == ArgumentForm::Value {
                origin.pos = self
                    .preserved_scalar_pos(arg, &value, inner, origin.source)
                    .unwrap_or_else(|| {
                        self.arg_pos(&value, Some((arg, env)))
                            .first()
                            .copied()
                            .unwrap_or(Pos::NONE)
                    });
            }
            if let Value::Vertex(w) = value {
                origin.source.get_or_insert(w);
            }
            vals.push(value);
        }
        if let Some(err) = missing {
            return Value::Bottom(err);
        }
        self.call_func_as(
            (f, &types),
            vals,
            origins,
            None,
            (args, env),
            (src, recorded),
        )
    }

    /// Unary plus and close preserve the operand's source. A
    /// resolved vertex can legitimately have no position (for example top).
    pub(super) fn preserved_scalar_pos(
        &self,
        expr: ExprId,
        value: &Value,
        called: Option<CallOrigin>,
        source: Option<VertexId>,
    ) -> Option<Pos> {
        if matches!(value, Value::Num(_))
            && matches!(
                self.prog.ir(expr),
                Ir::Unary {
                    op: crate::ir::UnOp::Pos,
                    ..
                }
            )
        {
            return Some(self.positive_operand_pos(expr, source));
        }
        let call = called?;
        if matches!(value, Value::Vertex(_) | Value::Bottom(_))
            || self.registry.lookup("", "close") != Some(call.func)
        {
            return None;
        }
        Some(match source {
            Some(w) => self
                .value_pos(self.store.deref(w))
                .first()
                .copied()
                .unwrap_or(Pos::NONE),
            None => self.prog.pos(call.expr),
        })
    }

    /// Marks `v` as part `part` of a call: its errors are reported at the call site (Go's
    /// `atCallSite`).
    fn mark_call_part(&mut self, v: VertexId, part: CallPart) {
        self.store.vm(v).extra().call_part = Some(part);
        self.call_parts = true;
    }

    /// Go's `signatureDefault`: the default a signature in `types` declares for parameter
    /// `pos` of `func`, evaluated.
    fn signature_default(&mut self, func: &Func, types: &[FuncType], pos: usize) -> Option<Value> {
        for &t in types {
            let lit = self.func_lit(t);
            let ms = self.match_builtin_params(&lit, func.params.len(), types);
            for (k, j) in ms.into_iter().enumerate() {
                if let (Some(j), Some(d)) = (j, lit.params[k].default)
                    && j == pos
                {
                    return Some(self.eval_expr(d, t.env));
                }
            }
        }
        None
    }

    /// Go's `applyParamTypes`: the arguments `args` constrained by the parameters of the
    /// signatures `types` of `func`, after checking what a function argument entitles.
    fn apply_param_types(
        &mut self,
        func: &Func,
        types: &[FuncType],
        mut args: Vec<Value>,
        (exprs, env): (&[ExprId], EnvId),
    ) -> Result<Vec<Value>, Bottom> {
        if types.is_empty() {
            return Ok(args);
        }
        let n = func.params.len();
        let lits: Vec<_> = types.iter().map(|&t| self.func_lit(t)).collect();
        let matches: Vec<_> = lits
            .iter()
            .map(|l| self.match_builtin_params(l, n, types))
            .collect();
        // The signatures of all types constraining a function argument are gathered first,
        // and the arguments checked as supplied, before any constraint is applied.
        let mut arg_sigs: Vec<(Vec<FuncType>, String)> =
            vec![(Vec::new(), String::new()); args.len()];
        for (k, &t) in types.iter().enumerate() {
            for (j, tp) in lits[k].params.iter().enumerate() {
                let Some(i) = matches[k][j].filter(|&i| i < args.len()) else {
                    continue;
                };
                if tp.value.is_none() || !self.kind_of(&args[i]).overlaps(Kind::FUNC) {
                    continue;
                }
                let sigs = self.func_type_constraints(t.env, tp.value);
                if sigs.is_empty() {
                    continue;
                }
                arg_sigs[i].0.extend(sigs);
                if arg_sigs[i].1.is_empty() {
                    arg_sigs[i].1 = func_param_name(&self.int, j, tp);
                }
            }
        }
        for (i, (sigs, name)) in arg_sigs.iter().enumerate() {
            if !sigs.is_empty() {
                let v = self.concrete(&args[i]);
                self.check_supplied_entitlement(sigs, Some(v), name)
                    .map_err(|b| (*b).clone())?;
            }
        }
        for (k, &t) in types.iter().enumerate() {
            for (j, tp) in lits[k].params.iter().enumerate() {
                let (Some(i), Some(x)) = (matches[k][j].filter(|&i| i < args.len()), tp.value)
                else {
                    continue;
                };
                // A kind-only constraint is enforced by the builtin's own parameter kind,
                // checked against the type when the two were unified.
                if let Some(kk) = self.kind_only_constraint(x)
                    && param_kind(func, i).leq(kk)
                {
                    continue;
                }
                let w = self.inline_vertex(t.env, &[(x, t.env)]);
                self.mark_call_part(w, CallPart::Args);
                // The argument as written, where it has a source, for its positions.
                let (expr, aenv) = match exprs.get(i) {
                    Some(&e) => (ConjExpr::Expr(e), env),
                    None => (ConjExpr::value(args[i].clone()), t.env),
                };
                self.store.vm(w).conjuncts.push(Conjunct {
                    expr,
                    env: aenv,
                    close: CloseCtx::default(),
                });
                self.finalize(w);
                let w = self.store.deref(w);
                if let Some(b) = self.store.v(w).err.clone()
                    && b.code != ErrCode::Incomplete
                {
                    return Err((*b).clone());
                }
                args[i] = self.concrete(&Value::Vertex(w));
            }
        }
        Ok(args)
    }

    /// Go's `applyResultTypes`: the result `v` of `func` constrained by the results of the
    /// signatures `types`.
    fn apply_result_types(&mut self, func: &Func, types: &[FuncType], v: Value) -> Value {
        if types.is_empty() || matches!(v, Value::Bottom(_)) {
            return v;
        }
        let mut rets = Vec::new();
        for &t in types {
            let Some(r) = self.func_lit(t).ret else {
                continue;
            };
            // A kind-only result constraint cannot reject what the builtin returns.
            if let Some(k) = self.kind_only_constraint(r)
                && func.result.leq(k)
            {
                continue;
            }
            rets.push((r, t.env));
        }
        let Some(&(_, env)) = rets.first() else {
            return v;
        };
        let w = self.inline_vertex(env, &rets);
        self.mark_call_part(w, CallPart::Result);
        self.store.vm(w).conjuncts.insert(
            0,
            Conjunct {
                expr: ConjExpr::value(v),
                env,
                close: CloseCtx::default(),
            },
        );
        self.finalize(w);
        Value::Vertex(self.store.deref(w))
    }

    /// Go's rawCall collects evaluation failures before completing the
    /// signature. A non-concrete builtin can accept a disjunction as is.
    fn argument_failure(
        &mut self,
        func: &Func,
        v: &Value,
        form: ArgumentForm,
        pos: Pos,
    ) -> Option<Arc<Bottom>> {
        match v {
            Value::Bottom(b) => {
                // A composite result must report a placeholder as a cycle.
                if b.is_placeholder() && matches!(func.result, Kind::STRUCT | Kind::LIST) {
                    return Some((**b).clone().arc());
                }
                Some(b.clone())
            }
            Value::Vertex(w) if !func.raw => {
                let x = self.store.v(self.store.deref(*w));
                if !x.is_disjunction
                    || x.err.is_some()
                    || (form == ArgumentForm::Value
                        && Disjunct::unique_default(x.disjuncts()).is_some())
                {
                    return None;
                }
                // Go's getDefault reports the error at the call site.
                let s = self.fmt_argument(v, form);
                let k = self.argument_kind(v, form);
                Some(
                    Bottom::incomplete(format!("unresolved disjunction {s} (type {})", k.name()))
                        .at(pos)
                        .primary_if_placed()
                        .arc(),
                )
            }
            _ => None,
        }
    }

    /// Calls builtin `f` with arguments `vals`, whose values come from `origins` (Go's
    /// `Pos(arg)`), or makes a validator of it when one argument is missing. `pos` is the
    /// call's position and `exprs` its argument expressions in `env`, if called from CUE.
    fn call_func_as(
        &mut self,
        (f, types): (FuncId, &[FuncType]),
        mut vals: Vec<Value>,
        origins: Vec<ArgumentOrigin>,
        validation: Option<(CloseCtx, &mut Vec<Arc<Bottom>>)>,
        (exprs, env): (&[ExprId], EnvId),
        (pos, recorded): (Pos, &mut bool),
    ) -> Value {
        let Some(func) = self.registry.func(f).cloned() else {
            return Value::bottom(Bottom::eval("unknown builtin"));
        };
        // The raw error builtin checks arity before reading its argument.
        if validation.is_none()
            && self.registry.lookup("", "error") != Some(f)
            && let Some(err) = vals
                .iter()
                .zip(&origins)
                .filter_map(|(v, origin)| self.argument_failure(&func, v, origin.form, pos))
                .reduce(crate::error::combine)
        {
            return Value::Bottom(err);
        }
        let want = func.params.len();
        // Trailing parameter defaults.
        let nd = func.defaults.len().min(want);
        // A validator is applied partially only if the parameter after the last argument has
        // no default (`path.Match("*c", "abc")` with `os` defaulted is a call).
        let partial = func.validator && vals.len() + 1 == want && vals.len() < want - nd;
        // Go's `completeArgs`: an omitted argument takes the default a signature declares
        // for the parameter, else the builtin's own.
        if !partial {
            for i in vals.len()..want {
                let v = match self.signature_default(&func, types, i) {
                    Some(v @ Value::Bottom(_)) => return v,
                    Some(v) => v,
                    None => match param_default(&func, i) {
                        Some(v) => v,
                        None => break,
                    },
                };
                vals.push(v);
            }
        }
        if partial {
            // NonConcrete arguments are evaluated with evalState. A
            // reference contributes its vertex even for a scalar schema.
            if func.raw {
                for ((value, origin), &expr) in vals.iter_mut().zip(&origins).zip(exprs) {
                    if let Some(w) = origin.source
                        && self.is_resolver(expr)
                    {
                        *value = Value::Vertex(w);
                    }
                }
            }
            return Value::Validator(Arc::new(Validator {
                func: f,
                close: CloseCtx::default(),
                schemas: (func.raw || self.registry.lookup("", "matchIf") == Some(f))
                    .then(|| (exprs.to_vec(), env)),
                args: vals,
                src: pos,
                arg_pos: origins.into_iter().map(|origin| origin.pos).collect(),
            }));
        }
        if vals.len() != want {
            let which = if vals.len() < want {
                "not enough"
            } else {
                "too many"
            };
            // Go's `checkArgs`: `addErrf(0, p, ...)` at the call.
            let b = Bottom::eval(format!(
                "{which} arguments in call to {} (have {}, want {want})",
                self.fmt_value(&Value::Func(f, None)),
                vals.len()
            ));
            return Value::bottom(b.at(pos).primary_if_placed());
        }
        let mut args = Vec::with_capacity(vals.len());
        // A non-concrete argument is found by the builtin reading it, where each failed read
        // replaces the error (Go's `CallCtxt.invalidArgType`): the last one is reported.
        let mut non_concrete = None;
        // A validator is checked without a call (`validateWithBuiltin`): no call position.
        let call_pos = validation.is_none().then_some(pos);
        for (i, v) in vals.into_iter().enumerate() {
            // Builtin.call returns a vertex's bottom before checking its
            // kind. finishCall then wraps that error at this call site.
            if func.raw
                && validation.is_none()
                && let Value::Vertex(w) = v
                && let node = self.store.v(self.store.deref(w))
                && node.in_temp
                && let Some(b) = &node.err
                && b.code == ErrCode::Incomplete
            {
                *recorded = false;
                return Value::bottom(Self::call_error(
                    &func.name,
                    crate::builtin::CallError::from_bottom(b),
                    pos,
                    false,
                    self.validator_src,
                ));
            }
            // or keeps a non-concrete list, but still checks the list parameter.
            if func.raw && self.registry.lookup("", "or") != Some(f) {
                // evalStateCI propagates a failed argument before the builtin runs.
                // A vertex with an incomplete child can still be used as a schema.
                let fault = match &v {
                    Value::Bottom(b) => Some(b.clone()),
                    Value::Vertex(w) => self.finalized_fault(*w),
                    _ => None,
                };
                if let Some(b) = fault
                    && func.name != "error"
                    && !b.is_incomplete()
                {
                    return Value::Bottom(b);
                }
                args.push(v);
                continue;
            }
            match self.check_arg(
                &func,
                i,
                &v,
                origins.get(i).copied().unwrap_or_default(),
                exprs.get(i).map(|&e| (e, env)),
                call_pos,
            ) {
                Ok(c) => args.push(c),
                Err((b, true)) => {
                    non_concrete = Some(b);
                    args.push(v);
                }
                Err((b, false)) => return b,
            }
        }
        if let Some(b) = non_concrete {
            return b;
        }
        if !func.raw {
            args = match self.apply_param_types(&func, types, args, (exprs, env)) {
                Ok(a) => a,
                Err(b) => return Value::bottom(b),
            };
        }
        let name = func.name.clone();
        let validating = validation.is_some();
        let outer = std::mem::replace(&mut self.builtin_source, pos);
        let mut call = Call {
            eng: self,
            pos,
            args,
            origins,
            name,
            validation,
            exprs: exprs.to_vec(),
            env,
        };
        *recorded = false;
        let result = func.imp.call(&mut call);
        self.builtin_source = outer;
        if let Err(stop) = self.check_host_limits() {
            return Value::Bottom(stop);
        }
        match result {
            Ok(v) => self.apply_result_types(&func, types, v.0),
            Err(e) => Value::bottom(Engine::call_error(
                &func.name,
                e,
                pos,
                validating,
                self.validator_src,
            )),
        }
    }

    /// Go's `Builtin.call` checks the parameter kind before invoking the
    /// builtin. This diagnostic is independent of the validator result.
    pub(crate) fn argument_kind_error(
        &mut self,
        func: &Func,
        i: usize,
        value: &Value,
        form: ArgumentForm,
        kind: Kind,
    ) -> Option<Bottom> {
        if kind.overlaps(param_kind(func, i)) {
            return None;
        }
        let shown = self.fmt_argument(value, form);
        Some(Bottom::eval(format!(
            "cannot use {shown} (type {}) as {} in argument {} to {}",
            kind.name(),
            func.params[i].name(),
            i + 1,
            func.name
        )))
    }

    /// Argument `i` of a call to `func`, checked as Go checks it before the call: its kind
    /// must fit the parameter's and a scalar must be concrete. A list or struct is passed as
    /// is; the builtin judges its contents (`json.Marshal` reports what is incomplete).
    fn check_arg(
        &mut self,
        func: &Func,
        i: usize,
        v: &Value,
        origin: ArgumentOrigin,
        arg: Option<(ExprId, EnvId)>,
        call_pos: Option<Pos>,
    ) -> Result<Value, (Value, bool)> {
        let form = origin.form;
        let c = if func.raw || form != ArgumentForm::Value {
            v.clone()
        } else {
            self.concrete(v)
        };
        // A vertex or default can reveal an error when made concrete.
        if let Some(b) = self.argument_failure(func, &c, form, call_pos.unwrap_or(Pos::NONE)) {
            return Err((Value::Bottom(b), false));
        }
        let k = self.argument_kind(&c, form);
        // Go requests fieldSetKnown for concrete builtin arguments.
        if let Value::Vertex(w) = c
            && let Some((_, at, ..)) = self.running_comp
        {
            self.freeze_fields(self.store.deref(w), super::fields::FieldRead::Reference(at));
        }
        if let Some(err) = self.argument_kind_error(func, i, &c, form, k) {
            // Go's `addErrf(code, Pos(a), …, a, …)`: at the argument's value, if it has a
            // position, then at where the argument is written (`appendNodePositions`).
            let at = if arg.is_some() {
                origin.pos
            } else {
                self.arg_pos(v, arg).first().copied().unwrap_or(Pos::NONE)
            };
            let mut b = err.at(at);
            if form == ArgumentForm::Value {
                b = b.primary_if_placed();
                if let Value::Vertex(w) = &c {
                    b = b.at_all(&self.node_positions(*w));
                }
            } else {
                b = b.primary();
                b.path = self.parked.last().map(|ctx| self.err_path(ctx.v));
            }
            return Err((Value::bottom(b), false));
        }
        if func.raw {
            return Ok(c);
        }
        let pk = param_kind(func, i);
        // A list parameter is read by the builtin itself (Go's `getList`, `cue.Value.List`),
        // which reports a value that is not a list yet.
        if !func.value_args
            && pk != Kind::LIST
            && !k.leq(Kind::COMPOSITE)
            && !self.is_concrete_deep(&c)
        {
            // Go reads a parameter of any kind as a `cue.Value`, which reports the index.
            let choices = i + 1 == func.params.len() && !func.choices.is_empty();
            let what = if pk == Kind::TOP {
                format!("argument {i}")
            } else {
                let actual = if choices { k & pk } else { k };
                format!("value {}", actual.name())
            };
            // Go's `Value.checkKind` error (a typed parameter) is at the argument value
            // (`mkErr`), wrapped by `finishCall` at the call. An argument to a parameter of
            // choices was unified with them in a new vertex first (`applyParamTypes`), which
            // has no position.
            let mut b = Bottom::incomplete(format!("non-concrete {what}"));
            if let Some(p) = call_pos {
                b.prepend(&format!("error in call to {}", func.name));
                b = b.at(p);
                if pk != Kind::TOP && k != Kind::TOP && !choices {
                    let at = self.arg_pos(&c, arg);
                    b = b.at_all(&at);
                }
            }
            return Err((Value::bottom(b.primary()), true));
        }
        if i + 1 == func.params.len()
            && !func.choices.is_empty()
            && let Value::Str(x) = &c
            && !func.choices.contains(&&**x)
        {
            let default = if func.defaults.is_empty() { "" } else { "*" };
            let alts = func
                .choices
                .iter()
                .map(|x| format!("{x:?}"))
                .collect::<Vec<_>>()
                .join(" | ");
            let at = self.arg_pos(&c, arg);
            return Err((
                Value::bottom(
                    Bottom::eval(format!(
                        "cannot use {} as {default}{alts} in argument {} to {}",
                        self.fmt_value(&c),
                        i + 1,
                        func.name
                    ))
                    .at_all(&at)
                    .primary(),
                ),
                false,
            ));
        }
        Ok(c)
    }

    /// Go's `Pos(a)` of an argument value, the position of its errors in `Builtin.call`:
    /// that of the value of the vertex it is or refers to, otherwise the argument
    /// expression's.
    pub(super) fn arg_pos(&mut self, v: &Value, arg: Option<(ExprId, EnvId)>) -> Vec<Pos> {
        let w = match (v, arg) {
            (Value::Vertex(w), _) => Some(*w),
            (_, Some((e, env))) => self.resolve(e, env).ok().flatten(),
            (_, None) => None,
        };
        match (w, arg) {
            (Some(w), _) => {
                let w = self.store.deref(w);
                // A struct or list value has none: Go's `StructMarker` has no source, nor has
                // the `ListMarker` of a list argument (`[1, ...]` is reported at its literal,
                // as `cue` v0.18 does, not at its `...`).
                let x = self.store.v(w);
                if x.is_struct || x.is_list {
                    return Vec::new();
                }
                self.value_pos(w)
            }
            (None, Some((e, _))) => vec![self.prog.pos(e)],
            (None, None) => Vec::new(),
        }
    }

    /// Checks a concrete value against a validator.
    pub(crate) fn run_validator(
        &mut self,
        vd: &Validator,
        val: &Value,
        pending: &mut Vec<Arc<Bottom>>,
    ) -> Result<(), Bottom> {
        let saved = std::mem::replace(&mut self.validator_src, vd.src);
        let r = self.run_validator_inner(vd, val, pending);
        self.validator_src = saved;
        r.map_err(|b| {
            let b = if vd.src.is_none() {
                b
            } else {
                let inner = b.pos.clone();
                Bottom {
                    pos: Vec::new(),
                    ..b
                }
                .at(vd.src)
                .primary()
                .at_all(&inner)
            };
            b.at_all(&vd.arg_pos)
        })
    }

    fn run_validator_inner(
        &mut self,
        vd: &Validator,
        val: &Value,
        pending: &mut Vec<Arc<Bottom>>,
    ) -> Result<(), Bottom> {
        let mut args = vec![val.clone()];
        args.extend(vd.args.iter().cloned());
        let mut origins = vec![ArgumentOrigin::default()];
        origins.extend(vd.arg_pos.iter().map(|&pos| ArgumentOrigin {
            pos,
            ..ArgumentOrigin::default()
        }));
        // Go's validateWithBuiltin uses the raw qualified name and omits raw arguments.
        let mut shown = String::new();
        if let Some(f) = self.registry.func(vd.func) {
            shown.push_str(&f.name);
            if !f.raw && !vd.args.is_empty() {
                // validateWithBuiltin calls c.String on each argument,
                // expanding named values in the failed check.
                self.write_validator_args(&mut shown, &vd.args, 0, false);
            }
        }
        match self.call_func_as(
            (vd.func, &[]),
            args,
            origins,
            Some((vd.close, pending)),
            vd.schemas
                .as_ref()
                .map_or((&[][..], EnvId(0)), |(xs, env)| (xs.as_slice(), *env)),
            (Pos::NONE, &mut false),
        ) {
            Value::Bool(true) => Ok(()),
            Value::Bool(false) => Err(Bottom::eval(format!(
                "invalid value {} (does not satisfy {shown})",
                self.fmt_value(val),
            ))),
            // Go's validateWithBuiltin wraps the builtin's error whatever its code.
            Value::Bottom(b) => {
                let mut b = (*b).clone();
                // validateWithBuiltin reports the wrapped error at the validated
                // node, even when a value in the validator arguments failed.
                b.path = None;
                b.take_relative();
                b.prepend(&format!(
                    "invalid value {} (does not satisfy {shown})",
                    self.fmt_value(val)
                ));
                Err(b)
            }
            _ => Ok(()),
        }
    }

    /// The end of Go's `Package.MustCompile`: the package is finalized, and a builtin that
    /// its CUE text gave signatures keeps the merged builtin as its only conjunct, without
    /// the positions of the text.
    pub(crate) fn seal_builtin_pkg(&mut self, root: VertexId) {
        self.finalize(root);
        let root = self.store.deref(root);
        for a in self.store.v(root).arcs.clone() {
            let a = self.store.deref(a);
            let x = self.store.v(a);
            let (Some(val @ Value::Func(_, Some(_))), Some(c)) =
                (x.scalar.clone(), x.conjuncts.first())
            else {
                continue;
            };
            let env = c.env;
            let vx = self.store.vm(a);
            vx.conjuncts = vec![Conjunct {
                expr: ConjExpr::value(val),
                env,
                close: CloseCtx::default(),
            }];
            vx.pos.clear();
            vx.scalar_pos = Pos::NONE;
        }
    }

    /// Fills a package root vertex with the members of a builtin package.
    pub(crate) fn install_builtin_pkg(&mut self, root: VertexId, idx: usize, env: EnvId) {
        // Like Go's package vertex, a builtin package is a struct of its members.
        self.store.vm(root).kind = crate::kind::Kind::STRUCT;
        let members = self.registry.package_members(idx).to_vec();
        for (name, val) in members {
            let label = crate::label::Label::ident(&mut self.int, &name, "");
            let a = self.store.push_arc(root, label);
            let ax = self.store.vm(a);
            ax.arc_type = crate::ir::ArcType::Member;
            // Go parses package constants as expressions in <builtin:name>.
            // A validator using one reports that source as an input position.
            let expr = if let Some(ir) = val.literal_ir() {
                let src = self.fmt_value(&val);
                let file = self.decoded_file(&format!("<builtin:{name}>"), &src);
                ConjExpr::Expr(self.prog.add(ir, Pos { file, offset: 0 }))
            } else {
                ConjExpr::value(val)
            };
            self.store.vm(a).conjuncts.push(Conjunct {
                expr,
                env,
                close: CloseCtx::default(),
            });
        }
    }
}

/// Go's `Builtin.IsValidator`: called with `n` arguments, `f` makes a validator.
fn is_validator(f: &Func, n: usize) -> bool {
    f.validator && n + 1 == f.params.len() && param_default(f, n).is_none()
}
