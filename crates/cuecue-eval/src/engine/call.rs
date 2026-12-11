//! Calling builtins and running validators.

use std::sync::Arc;

use crate::builtin::{Call, Func, FuncId};
use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::ir::{ExprId, Ir, Pos};
use crate::kind::Kind;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};
use crate::value::{Validator, Value};

impl Engine {
    /// Evaluates the call `call`, `func(args)`, at `src`.
    pub(crate) fn call(
        &mut self,
        call: ExprId,
        func: ExprId,
        args: &[ExprId],
        env: EnvId,
        src: Pos,
    ) -> Value {
        let fv = self.eval_expr(func, env);
        // ponytail: labeled builtin arguments bind positionally until the builtins carry
        // Go's `func(...)` signatures (step 4 of the functions port).
        let partial = matches!(self.prog.ir(call), Ir::Call { partial: true, .. });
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
        let f = match self.concrete(&fv) {
            Value::Fn(fv) => return self.call_fn(&fv, call, env, src),
            Value::Func(_) if partial => {
                let s = self.fmt_expr(func);
                return Value::bottom(
                    Bottom::eval(format!(
                        "partial application of builtin {s} is not supported"
                    ))
                    .primary(),
                );
            }
            Value::Func(f) => f,
            // A one-parameter validator (`net.IPv4`) can also be called directly.
            Value::Validator(vd) if vd.args.is_empty() => vd.func,
            Value::Vertex(w) if self.bare_validator(w).is_some() => {
                self.bare_validator(w).unwrap_or(FuncId(0))
            }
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
                };
                return Value::bottom(b);
            }
        };
        let vals: Vec<Value> = args.iter().map(|&a| self.eval_expr(a, env)).collect();
        let arg_pos: Vec<Pos> = (vals.iter().zip(args))
            .map(|(v, &a)| {
                self.arg_pos(v, Some((a, env)))
                    .first()
                    .copied()
                    .unwrap_or(Pos::NONE)
            })
            .collect();
        self.call_func_as(f, vals, &arg_pos, false, (args, env), src)
    }

    /// The function of a vertex holding just a one-parameter validator (a package member).
    fn bare_validator(&mut self, w: VertexId) -> Option<FuncId> {
        self.expand(w);
        let w = self.store.deref(w);
        match self.store.v(w).constraints() {
            [(Value::Validator(vd), _)] if vd.args.is_empty() => Some(vd.func),
            _ => None,
        }
    }

    /// Calls builtin `f` with arguments `vals`, whose values come from `arg_pos` (Go's
    /// `Pos(arg)`), or makes a validator of it when one argument is missing. `pos` is the
    /// call's position and `exprs` its argument expressions in `env`, if called from CUE.
    fn call_func_as(
        &mut self,
        f: FuncId,
        mut vals: Vec<Value>,
        arg_pos: &[Pos],
        validating: bool,
        (exprs, env): (&[ExprId], EnvId),
        pos: Pos,
    ) -> Value {
        let Some(func) = self.registry.func(f).cloned() else {
            return Value::bottom(Bottom::eval("unknown builtin"));
        };
        let want = func.params.len();
        // Trailing parameter defaults.
        let nd = func.defaults.len().min(want);
        // A validator is applied partially only if the parameter after the last argument has
        // no default (`path.Match("*c", "abc")` with `os` defaulted is a call).
        let partial = func.validator && vals.len() + 1 == want && vals.len() < want - nd;
        if !partial && vals.len() < want && vals.len() + nd >= want {
            let skip = nd - (want - vals.len());
            for c in &func.defaults[skip..] {
                vals.push(crate::builtin::const_value(c));
            }
        }
        if partial {
            for v in &vals {
                if let Value::Bottom(_) = v {
                    return v.clone();
                }
            }
            return Value::Validator(Arc::new(Validator {
                func: f,
                args: vals,
                src: pos,
                arg_pos: arg_pos.to_vec(),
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
                func.name,
                vals.len()
            ));
            return Value::bottom(b.at(pos).primary_if_placed());
        }
        let mut args = Vec::with_capacity(vals.len());
        // A non-concrete argument is found by the builtin reading it, where each failed read
        // replaces the error (Go's `CallCtxt.invalidArgType`): the last one is reported.
        let mut non_concrete = None;
        // A validator is checked without a call (`validateWithBuiltin`): no call position.
        let call_pos = (!pos.is_none()).then_some(pos);
        for (i, v) in vals.into_iter().enumerate() {
            if func.raw {
                args.push(v);
                continue;
            }
            match self.check_arg(&func, i, &v, exprs.get(i).map(|&e| (e, env)), call_pos) {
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
        let name = func.name.clone();
        let mut call = Call {
            eng: self,
            args,
            arg_pos: arg_pos.to_vec(),
            name,
            validating,
            exprs: exprs.to_vec(),
            env,
        };
        match func.imp.call(&mut call) {
            Ok(v) => v.0,
            Err(e) => {
                let mut b = Engine::call_error(&func, e, pos, validating);
                if func.name == "error" {
                    b.code = ErrCode::User;
                }
                Value::bottom(b)
            }
        }
    }

    /// Argument `i` of a call to `func`, checked as Go checks it before the call: its kind
    /// must fit the parameter's and a scalar must be concrete. A list or struct is passed as
    /// is; the builtin judges its contents (`json.Marshal` reports what is incomplete).
    fn check_arg(
        &mut self,
        func: &Func,
        i: usize,
        v: &Value,
        arg: Option<(ExprId, EnvId)>,
        call_pos: Option<Pos>,
    ) -> Result<Value, (Value, bool)> {
        let c = self.concrete(v);
        if let Value::Bottom(_) = c {
            return Err((c, false));
        }
        let k = self.kind_of(&c);
        if let Value::Vertex(w) = c
            && self.store.v(self.store.deref(w)).is_disjunction
        {
            let s = self.fmt_value(&c);
            // Go's `getDefault`: `addErrf(IncompleteError, c.pos(), ...)`, at the call.
            let mut b =
                Bottom::incomplete(format!("unresolved disjunction {s} (type {})", k.name()));
            if let Some(p) = call_pos {
                b = b.at(p).primary();
            }
            return Err((Value::bottom(b), false));
        }
        // A string is accepted where bytes are (Go declares those `bytes | string`).
        let pk = match func.params[i] {
            Kind::BYTES => Kind::BYTES | Kind::STRING,
            pk => pk,
        };
        if !k.overlaps(pk) {
            let s = self.fmt_value(&c);
            let at = self.arg_pos(&c, arg);
            return Err((
                Value::bottom(
                    Bottom::eval(format!(
                        "cannot use {s} (type {}) as {} in argument {} to {}",
                        k.name(),
                        func.params[i].name(),
                        i + 1,
                        func.name
                    ))
                    .at_all(&at)
                    .primary(),
                ),
                false,
            ));
        }
        // A list parameter is read by the builtin itself (Go's `getList`, `cue.Value.List`),
        // which reports a value that is not a list yet.
        if !func.value_args
            && pk != Kind::LIST
            && !k.leq(Kind::COMPOSITE)
            && !self.is_concrete_deep(&c)
        {
            // Go reads a parameter of any kind as a `cue.Value`, which reports the index.
            let what = if pk == Kind::TOP {
                format!("argument {i}")
            } else {
                format!("value {}", (k & pk).name())
            };
            // Go's `Value.checkKind` error (a typed parameter) is at the argument value
            // (`mkErr`), wrapped by `finishCall` at the call. An argument to a parameter of
            // choices was unified with them in a new vertex first (`applyParamTypes`), which
            // has no position.
            let choices = i + 1 == func.params.len() && !func.choices.is_empty();
            let mut b = Bottom::incomplete(format!(
                "error in call to {}: non-concrete {what}",
                func.name
            ));
            if let Some(p) = call_pos.filter(|_| pk != Kind::TOP) {
                b = b.at(p);
                if !choices {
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
    fn arg_pos(&mut self, v: &Value, arg: Option<(ExprId, EnvId)>) -> Vec<Pos> {
        let w = match (v, arg) {
            (Value::Vertex(w), _) => Some(*w),
            (_, Some((e, env))) => self.resolve(e, env).ok().flatten(),
            (_, None) => None,
        };
        match (w, arg) {
            (Some(w), _) => {
                let w = self.store.deref(w);
                // A struct or list value has none: Go's `StructMarker` has no source and a
                // `ListMarker`'s is only that of an ellipsis.
                // ponytail: the ellipsis position of an open list is not tracked.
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
    pub(crate) fn run_validator(&mut self, vd: &Validator, val: &Value) -> Result<(), Bottom> {
        self.run_validator_inner(vd, val).map_err(|mut b| {
            // An error listed on its own (matchN's failed schemas) that `Validate` made
            // (`ctx.Newf`) while the call was evaluated is at the call.
            // ponytail: also one the value already had, which Go keeps at its own position;
            // mark the errors `Validate` makes if that shows up.
            if !vd.src.is_none() {
                for c in &mut b.children {
                    if c.call_rel.is_some() && !c.primary {
                        let c = Arc::make_mut(c);
                        c.pos.retain(|p| *p != vd.src);
                        c.pos.insert(0, vd.src);
                        c.primary = true;
                    }
                }
            }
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

    fn run_validator_inner(&mut self, vd: &Validator, val: &Value) -> Result<(), Bottom> {
        let mut args = vec![val.clone()];
        args.extend(vd.args.iter().cloned());
        let mut arg_pos = vec![Pos::NONE];
        arg_pos.extend(&vd.arg_pos);
        // Validators over arbitrary values (`matchN`, `list.MatchN`) and those without
        // arguments (`time.Time`) print by name only.
        let shown = match self.registry.func(vd.func) {
            Some(f) if f.raw || vd.args.is_empty() => f.name.clone(),
            _ => self.fmt_value(&Value::Validator(Arc::new(vd.clone()))),
        };
        match self.call_func_as(vd.func, args, &arg_pos, true, (&[], EnvId(0)), Pos::NONE) {
            Value::Bool(true) => Ok(()),
            Value::Bool(false) => Err(Bottom::eval(format!(
                "invalid value {} (does not satisfy {shown})",
                self.fmt_value(val),
            ))),
            // Go's validateWithBuiltin wraps the builtin's error whatever its code.
            Value::Bottom(b) => {
                let mut b = (*b).clone();
                b.msg = format!(
                    "invalid value {} (does not satisfy {shown}): {}",
                    self.fmt_value(val),
                    b.msg
                );
                Err(b)
            }
            _ => Ok(()),
        }
    }

    /// Fills a package root vertex with the members of a builtin package.
    pub(crate) fn install_builtin_pkg(&mut self, root: VertexId, idx: usize, env: EnvId) {
        // Like Go's package vertex, a builtin package is a struct of its members.
        self.store.vm(root).kind = crate::kind::Kind::STRUCT;
        let members = self.registry.package_members(idx).to_vec();
        for (name, v) in members {
            let label = crate::label::Label::ident(&mut self.int, &name, "");
            let a = self.store.push_arc(root, label);
            let ax = self.store.vm(a);
            ax.arc_type = crate::ir::ArcType::Member;
            // A single-parameter validator is usable as a value: make it a validator.
            let val = match v {
                Value::Func(f)
                    if self
                        .registry
                        .func(f)
                        .is_some_and(|x| x.validator && x.params.len() == 1) =>
                {
                    Value::Validator(Arc::new(Validator::bare(f, Vec::new())))
                }
                other => other,
            };
            self.store.vm(a).conjuncts.push(Conjunct {
                expr: ConjExpr::Value(val),
                env,
                close: CloseCtx::default(),
            });
        }
    }
}
