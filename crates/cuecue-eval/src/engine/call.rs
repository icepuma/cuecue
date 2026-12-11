//! Calling builtins and running validators.

use std::sync::Arc;

use crate::builtin::{Call, Func, FuncId};
use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::ir::{ExprId, Pos};
use crate::kind::Kind;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};
use crate::value::{Validator, Value};

impl Engine {
    pub(crate) fn call(&mut self, func: ExprId, args: &[ExprId], env: EnvId) -> Value {
        let fv = self.eval_expr(func, env);
        let f = match self.concrete(&fv) {
            Value::Func(f) => f,
            // A one-parameter validator (`net.IPv4`) can also be called directly.
            Value::Validator(vd) if vd.args.is_empty() => vd.func,
            Value::Vertex(w) if self.bare_validator(w).is_some() => {
                self.bare_validator(w).unwrap_or(FuncId(0))
            }
            b @ Value::Bottom(_) => return b,
            other => {
                // Go prints the callee expression and the kind of its value.
                let s = self.fmt_expr(func);
                let k = self.kind_of(&other);
                let b = if k.overlaps(Kind::FUNC) {
                    Bottom::incomplete(format!(
                        "cannot call non-concrete value {s} (type {})",
                        k.name()
                    ))
                } else {
                    Bottom::eval(format!("cannot call non-function {s} (type {})", k.name()))
                };
                return Value::bottom(b);
            }
        };
        let vals: Vec<Value> = args.iter().map(|&a| self.eval_expr(a, env)).collect();
        let at = self.prog.pos(func);
        self.call_func_as(f, vals, false, args, env, at)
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

    fn call_func_as(
        &mut self,
        f: FuncId,
        mut vals: Vec<Value>,
        validating: bool,
        exprs: &[ExprId],
        env: EnvId,
        at: Pos,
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
            let pos = (exprs.iter().zip(&vals))
                .filter_map(|(&e, v)| self.arg_pos(e, v, env))
                .collect();
            return Value::Validator(Arc::new(Validator {
                func: f,
                args: vals,
                pos,
                call: true,
            }));
        }
        if vals.len() != want {
            let which = if vals.len() < want {
                "not enough"
            } else {
                "too many"
            };
            // Go's `checkArgs`: `addErrf(0, Pos(call), ..)`, positioned at the call.
            return Value::bottom(
                Bottom::eval(format!(
                    "{which} arguments in call to {} (have {}, want {want})",
                    func.name,
                    vals.len()
                ))
                .primary(),
            );
        }
        let mut args = Vec::with_capacity(vals.len());
        for (i, v) in vals.into_iter().enumerate() {
            if func.raw {
                args.push(v);
                continue;
            }
            let pos = exprs.get(i).and_then(|&e| self.arg_pos(e, &v, env));
            match self.check_arg(&func, i, &v, pos) {
                Ok(c) => args.push(c),
                Err(b) => return b,
            }
        }
        let name = func.name.clone();
        let mut call = Call {
            eng: self,
            args,
            name,
            validating,
            exprs: exprs.to_vec(),
            env,
        };
        match func.imp.call(&mut call) {
            Ok(v) => v.0,
            Err(mut e) => {
                // Go wraps the builtin's error at the call (`finishCall`'s
                // `NewPosf(Pos(callCtx.call), "error in call to %s")`): that is its position.
                // A validator's error is wrapped by `validateWithBuiltin` instead.
                e.raw |= validating;
                let mut b = Engine::call_error(&func, e);
                if !validating {
                    b = at_call(b, at);
                }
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
    /// Its kind errors are at the argument (Go's `addErrf(code, Pos(a), ..)`), at `pos`.
    fn check_arg(
        &mut self,
        func: &Func,
        i: usize,
        v: &Value,
        pos: Option<Pos>,
    ) -> Result<Value, Value> {
        let at = |b: Bottom| match pos {
            Some(p) => b.at(p).primary(),
            None => b,
        };
        let c = self.concrete(v);
        if let Value::Bottom(_) = c {
            return Err(c);
        }
        let k = self.kind_of(&c);
        if let Value::Vertex(w) = c
            && self.store.v(self.store.deref(w)).is_disjunction
        {
            let s = self.fmt_value(&c);
            return Err(Value::bottom(Bottom::incomplete(format!(
                "unresolved disjunction {s} (type {})",
                k.name()
            ))));
        }
        // A string is accepted where bytes are (Go declares those `bytes | string`).
        let pk = match func.params[i] {
            Kind::BYTES => Kind::BYTES | Kind::STRING,
            pk => pk,
        };
        if !k.overlaps(pk) {
            let s = self.fmt_value(&c);
            return Err(Value::bottom(at(Bottom::eval(format!(
                "cannot use {s} (type {}) as {} in argument {} to {}",
                k.name(),
                func.params[i].name(),
                i + 1,
                func.name
            )))));
        }
        if !func.value_args && !k.leq(Kind::COMPOSITE) && !self.is_concrete_deep(&c) {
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
            return Err(Value::bottom(at(Bottom::eval(format!(
                "cannot use {} as {default}{alts} in argument {} to {}",
                self.fmt_value(&c),
                i + 1,
                func.name
            )))));
        }
        Ok(c)
    }

    /// Go's `Pos(arg)` of a call argument `v`: where its value is written (that of the
    /// value, or else the first conjunct, of what a reference refers to), otherwise the
    /// expression's. A struct
    /// has none (Go's `StructMarker` has no source).
    pub(crate) fn arg_pos(&mut self, e: ExprId, v: &Value, env: EnvId) -> Option<Pos> {
        if let Value::Vertex(w) = v
            && self.store.v(self.store.deref(*w)).is_struct
        {
            return None;
        }
        let p = match self.resolve(e, env).ok().flatten() {
            Some(w) => {
                let w = self.store.deref(w);
                (self.value_pos(w).first().copied())
                    .or_else(|| self.conjunct_positions(w).first().copied())
            }
            None => None,
        };
        Some(p.unwrap_or_else(|| self.prog.pos(e)))
    }

    /// Checks a concrete value against a validator. A failure is positioned as Go's
    /// `validateWithBuiltin`: the positions of the validated value (`NewPosf` of `arg0`, a
    /// vertex's conjuncts) and of the arguments (`call.AddPositions`); the caller puts the
    /// validator's own position first.
    pub(crate) fn run_validator(&mut self, vd: &Validator, val: &Value) -> Result<(), Bottom> {
        self.run_validator0(vd, val).map_err(|mut b| {
            let mut ps = match val {
                Value::Vertex(w) => {
                    let w = self.store.deref(*w);
                    self.conjunct_positions(w)
                }
                _ => Vec::new(),
            };
            ps.extend(vd.pos.iter().copied());
            // The builtin's own error is wrapped: its positions follow.
            let child = std::mem::take(&mut b.pos);
            b.at_all(&ps).at_all(&child)
        })
    }

    fn run_validator0(&mut self, vd: &Validator, val: &Value) -> Result<(), Bottom> {
        let mut args = vec![val.clone()];
        args.extend(vd.args.iter().cloned());
        // Validators over arbitrary values (`matchN`, `list.MatchN`) and those without
        // arguments (`time.Time`) print by name only.
        let shown = match self.registry.func(vd.func) {
            Some(f) if f.raw || vd.args.is_empty() => f.name.clone(),
            _ => self.fmt_value(&Value::Validator(Arc::new(vd.clone()))),
        };
        match self.call_func_as(vd.func, args, true, &[], EnvId(0), Pos::NONE) {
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
                    Value::Validator(Arc::new(Validator {
                        func: f,
                        args: Vec::new(),
                        pos: Vec::new(),
                        call: false,
                    }))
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

/// Go's `errors.Wrap(NewPosf(Pos(call), "error in call to %s"), err)`: the call is the
/// position of the error and of each error wrapped in it, before their own.
fn at_call(mut b: Bottom, at: Pos) -> Bottom {
    b.children = (b.children.iter())
        .map(|c| Arc::new(at_call((**c).clone(), at)))
        .collect();
    b.first_at(at).primary()
}
