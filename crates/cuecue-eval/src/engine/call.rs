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
        let mut vals = Vec::with_capacity(args.len());
        let mut arg_pos = Vec::with_capacity(args.len());
        for &a in args {
            let v = self.eval_expr(a, env);
            arg_pos.push(self.arg_pos(a, env, &v));
            vals.push(v);
        }
        self.call_func_as(f, vals, &arg_pos, false, (src, args, env))
    }

    /// Go's `Pos` of an argument value: where a scalar came from (through a reference, the
    /// value it resolves to), none for a list or struct.
    fn arg_pos(&mut self, e: ExprId, env: EnvId, v: &Value) -> Pos {
        if let Value::Vertex(_) = v {
            return Pos::NONE;
        }
        if matches!(
            self.prog.ir(e),
            Ir::FieldRef { .. }
                | Ir::Selector { .. }
                | Ir::Index { .. }
                | Ir::LetRef { .. }
                | Ir::ValueRef { .. }
        ) && let Ok(Some(w)) = self.resolve(e, env)
        {
            let w = self.store.deref(w);
            return self.store.v(w).scalar_pos;
        }
        self.prog.pos(e)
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

    /// Calls builtin `f` with arguments `vals` from `arg_pos` (or makes a validator of it when
    /// one argument is missing); `site` is the call's position and, called from CUE, its
    /// argument expressions and their environment.
    fn call_func_as(
        &mut self,
        f: FuncId,
        mut vals: Vec<Value>,
        arg_pos: &[Pos],
        validating: bool,
        (src, exprs, env): (Pos, &[ExprId], EnvId),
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
                src,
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
            return Value::bottom(b.at(src).primary_if_placed());
        }
        let mut args = Vec::with_capacity(vals.len());
        for (i, v) in vals.into_iter().enumerate() {
            if func.raw {
                args.push(v);
                continue;
            }
            let at = arg_pos.get(i).copied().unwrap_or(Pos::NONE);
            match self.check_arg(&func, i, &v, (at, src), !func.value_args) {
                Ok(c) => args.push(c),
                Err(b) => return b,
            }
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
                let mut b = Engine::call_error(&func, e, src, validating);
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
    /// A rejected argument is reported at `at`, where it came from; `src` is the call. With `accessor`, the
    /// argument is also checked as Go's typed accessors (`CallCtxt.String`) read it: concrete
    /// and, for a restricted parameter, one of its choices.
    fn check_arg(
        &mut self,
        func: &Func,
        i: usize,
        v: &Value,
        (at, src): (Pos, Pos),
        accessor: bool,
    ) -> Result<Value, Value> {
        let c = self.concrete(v);
        if let Value::Bottom(_) = c {
            return Err(c);
        }
        let k = self.kind_of(&c);
        if let Value::Vertex(w) = c
            && self.store.v(self.store.deref(w)).is_disjunction
        {
            let s = self.fmt_value(&c);
            // Go's `getDefault`: `addErrf(IncompleteError, c.pos(), ...)`, at the call.
            let b = Bottom::incomplete(format!("unresolved disjunction {s} (type {})", k.name()));
            return Err(Value::bottom(b.at(src).primary_if_placed()));
        }
        // A string is accepted where bytes are (Go declares those `bytes | string`).
        let pk = match func.params[i] {
            Kind::BYTES => Kind::BYTES | Kind::STRING,
            pk => pk,
        };
        if !k.overlaps(pk) {
            let s = self.fmt_value(&c);
            return Err(Value::bottom(
                Bottom::eval(format!(
                    "cannot use {s} (type {}) as {} in argument {} to {}",
                    k.name(),
                    func.params[i].name(),
                    i + 1,
                    func.name
                ))
                .at(at)
                .primary_if_placed(),
            ));
        }
        // A list parameter is read by the builtin itself (Go's `getList`, `cue.Value.List`),
        // which reports a value that is not a list yet.
        if !accessor {
            return Ok(c);
        }
        if pk != Kind::LIST && !k.leq(Kind::COMPOSITE) && !self.is_concrete_deep(&c) {
            // Go reads a parameter of any kind as a `cue.Value`, which reports the index.
            let what = if pk == Kind::TOP {
                format!("argument {i}")
            } else {
                format!("value {}", (k & pk).name())
            };
            return Err(Value::bottom(
                Bottom::incomplete(format!(
                    "error in call to {}: non-concrete {what}",
                    func.name
                ))
                .primary(),
            ));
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
            return Err(Value::bottom(
                Bottom::eval(format!(
                    "cannot use {} as {default}{alts} in argument {} to {}",
                    self.fmt_value(&c),
                    i + 1,
                    func.name
                ))
                .at(at)
                .primary_if_placed(),
            ));
        }
        Ok(c)
    }

    /// Checks a concrete value against a validator. Like Go's `validateWithBuiltin`, a failure
    /// is reported at the validator's call first, then at its arguments and the builtin's own
    /// positions; the caller adds those of the validated value.
    pub(crate) fn run_validator(&mut self, vd: &Validator, val: &Value) -> Result<(), Bottom> {
        self.run_validator_inner(vd, val).map_err(|b| {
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
        match self.call_func_as(vd.func, args, &arg_pos, true, (Pos::NONE, &[], EnvId(0))) {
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
