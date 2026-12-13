//! Function values and calls (experiment `functions`): Go's `FuncValue.call` and
//! `nodeContext.scheduleFuncCall` (internal/core/adt/expr.go).
//!
//! A call binds its arguments to parameters, then evaluates a fresh result vertex holding the
//! body, evaluated in an environment whose vertex is the activation: one arc per parameter,
//! holding the argument and the parameter's constraint (and default when unbound). The
//! constraints and the result type are evaluated in the closure environment. Function types
//! the value was unified with add their constraints too.

use std::sync::Arc;

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::hash::FxMap;
use crate::ir::{ArcType, ExprId, FuncLit, Ir, Pos};
use crate::label::Label;
use crate::store::{CallPart, CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};
use crate::value::{FuncType, FuncValue, Value};

/// An activation arc to create: its label, arc type, the argument bound and the parameter
/// index.
type ParamArc = (Label, ArcType, Option<(ExprId, EnvId)>, usize);

/// A call in progress, for structural cycle detection (Go's `FuncCallRef` on the
/// cycle-reference chain): re-entering the same call site with the same closure is
/// recursion.
#[derive(Clone, Debug)]
pub(crate) struct CallFrame {
    pub id: u32,
    pub call: ExprId,
    pub head: FuncType,
    pub types: Vec<FuncType>,
    cyclic: bool,
}

impl Engine {
    /// The literal of a function type.
    pub(crate) fn func_lit(&self, t: FuncType) -> Arc<FuncLit> {
        match self.prog.ir(t.lit) {
            Ir::Func(f) => f.clone(),
            _ => Arc::new(FuncLit {
                params: Vec::new(),
                ret: None,
                body: None,
                open: false,
            }),
        }
    }

    /// Go's `Function.evaluate`: the literal closed over `env`.
    pub(crate) fn func_value(&mut self, e: ExprId, env: EnvId) -> Value {
        let born = self.env_chain(env).iter().map(|c| c.id).collect();
        Value::Fn(Arc::new(FuncValue {
            head: FuncType { lit: e, env },
            types: Vec::new(),
            args: Vec::new(),
            born,
        }))
    }

    /// Go's `Function.scheduleDefaultCheck`: the literal's defaults are checked against their
    /// constraints once the vertex of its closure has completed its arcs, or now if it has;
    /// `holder`, which holds the function, receives the error.
    pub(crate) fn schedule_default_check(&mut self, t: FuncType, holder: VertexId) {
        let lit = self.func_lit(t);
        if lit.params.iter().all(|p| p.default.is_none()) || self.defaults_checked.contains(&t) {
            return;
        }
        let ev = self.store.deref(self.store.env(t.env).vertex);
        if self.store.v(ev).status < crate::store::Status::Final {
            self.default_checks.entry(ev).or_default().push((t, holder));
            return;
        }
        if let Some(b) = self.check_defaults(t) {
            self.add_err(holder, b.arc());
        }
    }

    /// Runs the default checks deferred until `v` completed its arcs.
    pub(crate) fn run_default_checks(&mut self, v: VertexId) {
        if self.default_checks.is_empty() {
            return;
        }
        let Some(checks) = self.default_checks.remove(&v) else {
            return;
        };
        for (t, holder) in checks {
            if let Some(b) = self.check_defaults(t) {
                self.add_err(holder, b.arc());
            }
        }
    }

    /// Go's `Function.checkDefaults`: each declared default against its parameter's
    /// constraint, in the closure environment, once per literal and closure.
    fn check_defaults(&mut self, t: FuncType) -> Option<Bottom> {
        if !self.defaults_checked.insert(t) {
            return None;
        }
        let lit = self.func_lit(t);
        for (i, p) in lit.params.iter().enumerate() {
            let (Some(d), Some(c)) = (p.default, p.value) else {
                continue;
            };
            if let Some(b) = self.check_param_default(t.env, i, p, d, c) {
                return Some(b);
            }
        }
        None
    }

    /// Go's `checkFuncParamDefault`.
    fn check_param_default(
        &mut self,
        env: EnvId,
        i: usize,
        p: &crate::ir::FuncParam,
        d: ExprId,
        c: ExprId,
    ) -> Option<Bottom> {
        let at = self.prog.pos(d);
        let name = crate::engine::funcsig::func_param_name(&self.int, i, p);
        let wrap = |b: &Bottom| wrap_err(b, at, &format!("invalid default for parameter {name}"));
        if let Value::Bottom(b) = self.eval_expr(d, env) {
            return (!uncheckable(&b)).then(|| wrap(&b));
        }
        if let Value::Bottom(_) = self.eval_expr(c, env) {
            return None;
        }
        let v = self.inline_vertex(env, &[(d, env), (c, env)]);
        self.finalize(v);
        let v = self.store.deref(v);
        let b = self.store.v(v).err.clone()?;
        (!uncheckable(&b)).then(|| wrap(&b))
    }

    /// Go's `anonParamLabel`: the activation arc of anonymous parameter `i`.
    fn anon_param_label(&mut self, i: usize) -> Label {
        Label::string(&mut self.int, &format!("arg{i}"))
    }

    /// The activation label of parameter `i` of `lit`.
    fn param_local(&mut self, lit: &FuncLit, i: usize) -> Label {
        match lit.params[i].local {
            Some(l) => l,
            None => self.anon_param_label(i),
        }
    }

    /// Calls the function value `fv` as `call`, made in `env` (Go's `FuncValue.call`).
    pub(crate) fn call_fn(
        &mut self,
        fv: &Arc<FuncValue>,
        call: ExprId,
        env: EnvId,
        src: Pos,
    ) -> Value {
        let key = (call, env, fv.clone());
        if let Some(value) = self.call_results.get(&key) {
            return value.clone();
        }
        let value = self.eval_fn_call(fv, call, env, src, false);
        if !matches!(value, Value::Bottom(_)) {
            self.call_results.insert(key, value.clone());
        }
        value
    }

    fn eval_fn_call(
        &mut self,
        fv: &FuncValue,
        call: ExprId,
        env: EnvId,
        src: Pos,
        applying: bool,
    ) -> Value {
        let lit = self.func_lit(fv.head);
        let Some(body) = lit.body else {
            return err("cannot call function without implementation");
        };
        let (args, labels, partial) = match self.prog.ir(call) {
            Ir::Call {
                args,
                labels,
                partial,
                ..
            } => (args.clone(), labels.clone(), *partial),
            _ => return err("invalid call"),
        };
        let label_at = |j: usize| labels.get(j).copied().flatten();

        // Phase 1: bind arguments to parameters.
        let n = lit.params.len();
        let mut bindings = fv.args.clone();
        bindings.resize(n, None);
        let mut used = vec![false; args.len()];
        let (by_label, _) = self.func_param_labels(&lit, &fv.types);
        let mut next_pos = 0;
        for (i, p) in lit.params.iter().enumerate() {
            if bindings[i].is_some() {
                continue;
            }
            let mut arg = None;
            if p.positional {
                while next_pos < args.len() && label_at(next_pos).is_some() {
                    next_pos += 1;
                }
                if next_pos < args.len() {
                    arg = Some(args[next_pos]);
                    used[next_pos] = true;
                    next_pos += 1;
                }
            }
            let mut bound_label = None;
            for (j, l) in labels.iter().enumerate() {
                let Some(l) = *l else { continue };
                if by_label.get(&l) != Some(&Some(i)) {
                    continue;
                }
                if bound_label.is_some() {
                    return err(format!("duplicate argument {}", l.selector(&self.int)));
                }
                if arg.is_some() {
                    return err(format!(
                        "argument {} provided by position and label",
                        l.selector(&self.int)
                    ));
                }
                arg = Some(args[j]);
                used[j] = true;
                bound_label = Some(l);
            }
            if let Some(a) = arg {
                if let Err(b) = self.check_entitlement(fv, i, a, env) {
                    return Value::Bottom(b);
                }
                bindings[i] = Some((a, env));
            }
        }
        let unused = |this: &Engine| -> Option<Value> {
            let j = used.iter().position(|u| !u)?;
            Some(match label_at(j) {
                Some(l) => err(format!("unknown argument {}", l.selector(&this.int))),
                None => err("too many positional arguments in function call"),
            })
        };
        if partial {
            if let Some(b) = unused(self) {
                return b;
            }
            return Value::Fn(Arc::new(FuncValue {
                head: fv.head,
                types: fv.types.clone(),
                args: bindings,
                born: fv.born.clone(),
            }));
        }

        // Phase 2: complete the call.
        let mut arcs: Vec<ParamArc> = Vec::new();
        for (i, p) in lit.params.iter().enumerate() {
            let arg = bindings[i];
            let arc_type = self.func_param_arc_type(&lit, &fv.types, i);
            let has_default = self.func_param_has_default(&lit, &fv.types, i);
            if arg.is_none() && arc_type != ArcType::Optional && !has_default {
                let msg = match (arc_type, p.label) {
                    (ArcType::Required, l) => format!(
                        "missing required argument {}",
                        l.map_or_else(String::new, |l| l.selector(&self.int))
                    ),
                    (_, Some(l)) => format!("missing argument {}", l.selector(&self.int)),
                    (_, None) => "not enough arguments in function call".to_owned(),
                };
                return err(msg);
            }
            let local = self.param_local(&lit, i);
            if arg.is_none() && p.value.is_none() && !has_default {
                continue;
            }
            if arg.is_none()
                && let Err(b) = self.check_default_entitlement(fv, i)
            {
                return Value::Bottom(b);
            }
            let at = if arg.is_none() && p.arc == ArcType::Optional && !has_default {
                ArcType::Optional
            } else {
                ArcType::Member
            };
            arcs.push((local, at, arg, i));
        }
        if let Some(b) = unused(self) {
            return b;
        }

        // Go's detectCycle marks a repeated anchor cyclic on a fresh result.
        // When applying a successful result to an existing node, distinct
        // call sites can supply new evidence. The same reference cannot.
        let chain = self.env_chain(env);
        let repeated = chain.iter().any(|c| {
            c.call == call
                && c.head.lit == fv.head.lit
                && ((c.head.env == fv.head.env && c.types == fv.types) || fv.born.contains(&c.id))
        });
        let cyclic = repeated || (!applying && chain.iter().any(|c| c.head == fv.head));
        let inherited = chain.iter().any(|c| c.cyclic);
        if cyclic && inherited {
            return Value::bottom(
                Bottom::new(ErrCode::StructuralCycle, "structural cycle")
                    .at(src)
                    .primary_if_placed(),
            );
        }

        // The activation: one arc per parameter.
        let act = self.store.new_vertex(Label::index(0), None);
        {
            let ax = self.store.vm(act);
            ax.is_struct = true;
            ax.is_disjunct = true;
            ax.arc_type = ArcType::Member;
            ax.status = crate::store::Status::Final;
            ax.extra().call_part = Some(CallPart::Args);
        }
        self.call_parts = true;
        // What the call evaluates carries the call on its chain (Go's anchored `CloseInfo`):
        // the body's environment, and copies of the closure environments its constraints,
        // defaults and result types are evaluated in, are registered with it. A conjunct
        // re-evaluated after the call returned (a result unified into a field) still sees it.
        self.next_call += 1;
        let mut inner = chain;
        inner.push(CallFrame {
            id: self.next_call,
            cyclic,
            call,
            head: fv.head,
            types: fv.types.clone(),
        });
        let inner: Arc<[CallFrame]> = inner.into();
        let closure = self.chained_env(fv.head.env, &inner);
        let mut param_arc: Vec<Option<VertexId>> = vec![None; n];
        for &(local, at, arg, i) in &arcs {
            let a = self.store.push_arc(act, local);
            let ax = self.store.vm(a);
            ax.arc_type = at;
            ax.is_disjunct = true;
            // An argument is evaluated in the caller's environment, with the caller's chain
            // (Go's `IsFuncArg`).
            if let Some((x, xenv)) = arg {
                ax.conjuncts.push(conj(ConjExpr::Expr(x), xenv));
            }
            param_arc[i] = Some(a);
        }
        // Go's `scheduleFuncCall`: the constraints and defaults of the function and of the
        // types it was unified with.
        for (i, p) in lit.params.iter().enumerate() {
            let Some(a) = param_arc[i] else { continue };
            if let Some(d) = p.default
                && bindings[i].is_none()
            {
                self.store
                    .vm(a)
                    .conjuncts
                    .push(conj(ConjExpr::Expr(d), closure));
            }
            if let Some(v) = p.value {
                self.store
                    .vm(a)
                    .conjuncts
                    .push(conj(ConjExpr::Expr(v), closure));
            }
        }
        let mut result_conj = Vec::new();
        for t in &fv.types {
            let tl = self.func_lit(*t);
            let tenv = self.chained_env(t.env, &inner);
            let matches = self.match_params_to_value(&tl, &lit, &fv.types);
            for (k, tp) in tl.params.iter().enumerate() {
                let Some(vi) = matches[k] else { continue };
                let Some(a) = param_arc[vi] else { continue };
                if let Some(d) = tp.default
                    && bindings[vi].is_none()
                {
                    self.store
                        .vm(a)
                        .conjuncts
                        .push(conj(ConjExpr::Expr(d), tenv));
                }
                if let Some(v) = tp.value {
                    self.store
                        .vm(a)
                        .conjuncts
                        .push(conj(ConjExpr::Expr(v), tenv));
                }
            }
            if let Some(r) = tl.ret {
                result_conj.push(conj(ConjExpr::Expr(r), tenv));
            }
        }
        let body_env = self.new_env(Some(fv.head.env), act);
        self.env_chains.insert(body_env, inner);
        result_conj.push(conj(ConjExpr::Expr(body), body_env));
        if let Some(r) = lit.ret {
            result_conj.push(conj(ConjExpr::Expr(r), closure));
        }

        if inherited {
            for c in &mut result_conj {
                c.close.cycle = crate::store::CycleType::Cyclic;
            }
        }
        let result = self.store.new_vertex(Label::index(0), None);
        {
            let rx = self.store.vm(result);
            rx.arc_type = ArcType::Member;
            rx.is_disjunct = true;
            rx.conjuncts = result_conj;
            rx.extra().call_part = Some(CallPart::Result);
        }
        self.call_parts = true;
        // The call is the source while its detached result is finalized.
        let outer = self.operand_source.replace((result, src));
        let source = std::mem::replace(&mut self.sharing_source, src);
        self.finalize(result);
        self.sharing_source = source;
        self.operand_source = outer;
        if let Some(b) = self.fn_call_error(result, &param_arc) {
            return Value::Bottom(b);
        }
        if cyclic && !repeated {
            return self.eval_fn_call(fv, call, env, src, true);
        }
        // Keep the result's source for both a returned closure and a
        // non-concrete type supplied by the return constraint.
        match self.value_of(result) {
            Value::Fn(_) | Value::Basic(_) => Value::Vertex(result),
            other => other,
        }
    }

    /// The error of a finished call: a definite one of the result, else one of an argument
    /// (an argument conflicting with its constraint fails the call even if the body does
    /// not use it).
    fn fn_call_error(
        &mut self,
        result: VertexId,
        param_arc: &[Option<VertexId>],
    ) -> Option<Arc<Bottom>> {
        let r = self.store.deref(result);
        if let Some(b) = self.store.v(r).err.clone()
            && b.code != ErrCode::Incomplete
        {
            return Some(b);
        }
        for a in param_arc.iter().flatten() {
            self.finalize(*a);
            // Go's `Vertex.Bottom` of the finalized arc: its error, or that of a field it
            // took over (`AddChildError`).
            if let Some((_, b)) = self.fault(*a) {
                return Some(b);
            }
        }
        None
    }

    /// Go's `funcParamLabels`: the callable labels of a function value, by parameter index;
    /// `None` for a label naming several. Also returns the first ambiguous label.
    pub(crate) fn func_param_labels(
        &self,
        lit: &FuncLit,
        types: &[FuncType],
    ) -> (FxMap<Label, Option<usize>>, Option<Label>) {
        let mut by_label: FxMap<Label, Option<usize>> = FxMap::default();
        let mut ambiguous = None;
        let mut add = |l: Option<Label>, pos: usize| {
            let Some(l) = l else { return };
            match by_label.get(&l) {
                Some(&prev) if prev != Some(pos) => {
                    by_label.insert(l, None);
                    ambiguous.get_or_insert(l);
                }
                Some(_) => {}
                None => {
                    by_label.insert(l, Some(pos));
                }
            }
        };
        for (i, p) in lit.params.iter().enumerate() {
            add(p.label, i);
        }
        for t in types {
            let tl = self.func_lit(*t);
            let matches = match_params(&tl, lit, false);
            for (i, p) in tl.params.iter().enumerate() {
                if p.positional
                    && let Some(j) = matches[i]
                {
                    add(p.label, j);
                }
            }
        }
        (by_label, ambiguous)
    }

    /// Go's `matchFuncParamsToValue`: the parameter of the value `lit` each parameter of
    /// signature `x` selects, through the value's whole callable label surface.
    pub(crate) fn match_params_to_value(
        &self,
        x: &FuncLit,
        lit: &FuncLit,
        types: &[FuncType],
    ) -> Vec<Option<usize>> {
        let (by_label, _) = self.func_param_labels(lit, types);
        let mut matches = vec![None; x.params.len()];
        let mut used = vec![false; lit.params.len()];
        let mut pos = 0;
        for (i, p) in x.params.iter().enumerate() {
            let j = if p.positional {
                let j = match_param(lit, None, pos).map(|(j, _)| j);
                pos += 1;
                j
            } else {
                p.label.and_then(|l| by_label.get(&l).copied().flatten())
            };
            if let Some(j) = j
                && !used[j]
            {
                matches[i] = Some(j);
                used[j] = true;
            }
        }
        matches
    }

    /// Go's `FuncParamHasDefault`: parameter `i` of `lit` declares a default, itself or
    /// through a signature attached to it.
    pub(crate) fn func_param_has_default(
        &self,
        lit: &FuncLit,
        types: &[FuncType],
        i: usize,
    ) -> bool {
        if lit.params[i].default.is_some() {
            return true;
        }
        types.iter().any(|t| {
            let tl = self.func_lit(*t);
            let matches = self.match_params_to_value(&tl, lit, types);
            tl.params
                .iter()
                .enumerate()
                .any(|(j, tp)| tp.default.is_some() && matches[j] == Some(i))
        })
    }

    /// Go's `FuncParamArcType`: the strictest marking of parameter `i` among the function
    /// and the signatures matching it.
    pub(crate) fn func_param_arc_type(
        &self,
        lit: &FuncLit,
        types: &[FuncType],
        i: usize,
    ) -> ArcType {
        let mut a = lit.params[i].arc;
        for t in types {
            let tl = self.func_lit(*t);
            let matches = self.match_params_to_value(&tl, lit, types);
            for (j, tp) in tl.params.iter().enumerate() {
                if matches[j] == Some(i) && tp.arc < a {
                    a = tp.arc;
                }
            }
        }
        a
    }

    /// The calls an expression evaluated in `env` is part of: those registered for the
    /// nearest enclosing environment (see `call_fn`), none outside calls.
    pub(crate) fn env_chain(&self, env: EnvId) -> Vec<CallFrame> {
        if self.env_chains.is_empty() {
            return Vec::new();
        }
        let mut cur = Some(env);
        while let Some(e) = cur {
            if let Some(ch) = self.env_chains.get(&e) {
                return ch.to_vec();
            }
            cur = self.store.env(e).up;
        }
        Vec::new()
    }

    /// A copy of environment `e` registered with the call chain `chain`: it resolves as
    /// `e` does.
    fn chained_env(&mut self, e: EnvId, chain: &Arc<[CallFrame]>) -> EnvId {
        let x = *self.store.env(e);
        let c = self.store.new_env(x);
        self.env_chains.insert(c, chain.clone());
        c
    }
}

/// An evaluation error.
/// Go's `uncheckableDefault`: an incomplete value or a cycle leaves a check undone.
fn uncheckable(b: &Bottom) -> bool {
    matches!(
        b.code,
        ErrCode::Incomplete | ErrCode::Cycle | ErrCode::StructuralCycle
    )
}

/// Go's `errors.Wrapf(b, at, msg)`: `msg: b` at `at`, keeping `b`'s positions, without a
/// path.
pub(crate) fn wrap_err(b: &Bottom, at: Pos, msg: &str) -> Bottom {
    let mut w = Bottom::new(b.code, format!("{msg}: {}", b.msg)).at(at);
    w = w.at_all(&b.pos).primary_if_placed();
    w.path = Some(Vec::new());
    w.wrap = u32::try_from(msg.len()).unwrap_or(0);
    w
}

/// An evaluation error of a call, at the call (Go's `OpContext.NewErrf`).
fn err(msg: impl Into<String>) -> Value {
    Value::bottom(Bottom::eval(msg).primary())
}

fn conj(expr: ConjExpr, env: EnvId) -> Conjunct {
    Conjunct {
        expr,
        env,
        close: CloseCtx::default(),
    }
}

/// Go's `MatchFuncParam`: the parameter of `lit` with `label`, or else the positional one at
/// `pos`, with its index.
pub(crate) fn match_param(
    lit: &FuncLit,
    label: Option<Label>,
    pos: usize,
) -> Option<(usize, &crate::ir::FuncParam)> {
    if let Some(l) = label {
        return lit
            .params
            .iter()
            .enumerate()
            .find(|(_, q)| q.label == Some(l));
    }
    lit.params
        .iter()
        .enumerate()
        .filter(|(_, q)| q.positional)
        .nth(pos)
}

/// Go's `matchFuncParams`: the parameter of `y` each parameter of `x` declares. With
/// `by_label` (a meet of two types), a labeled positional parameter without a counterpart at
/// its ordinal matches a name-only one with its label.
pub(crate) fn match_params(x: &FuncLit, y: &FuncLit, by_label: bool) -> Vec<Option<usize>> {
    let mut matches = vec![None; x.params.len()];
    let mut used = vec![false; y.params.len()];
    let mut pos = 0;
    for (i, p) in x.params.iter().enumerate() {
        let j = if p.positional {
            let mut j = match_param(y, None, pos).map(|(j, _)| j);
            pos += 1;
            if j.is_none()
                && by_label
                && let Some(l) = p.label
            {
                j = match_param(y, Some(l), 0)
                    .filter(|(_, q)| !q.positional)
                    .map(|(j, _)| j);
            }
            j
        } else {
            p.label
                .and_then(|l| match_param(y, Some(l), 0))
                .map(|(j, _)| j)
        };
        if let Some(j) = j
            && !used[j]
        {
            matches[i] = Some(j);
            used[j] = true;
        }
    }
    matches
}
