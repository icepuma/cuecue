//! Builtins with function types (experiment `functions`): Go's `mergeBuiltinFunc`,
//! `mergeBuiltins`, `checkBuiltinTightening` and the label binding of calls to builtins
//! (internal/core/adt/funcsig.go).

use std::sync::Arc;

use crate::builtin::{Func, FuncId, const_value};
use crate::engine::Engine;
use crate::engine::funcsig::{fail, func_param_name, positional_label_conflict};
use crate::error::{Bottom, ErrCode};
use crate::hash::FxMap;
use crate::ir::{ArcType, ExprId, FuncLit};
use crate::kind::Kind;
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId};
use crate::value::{FuncType, FuncValue, Value};

/// The function types of a builtin value (Go's `Builtin.Types`).
pub(crate) type Types = Option<Arc<Vec<FuncType>>>;

/// Go's `Param.Kind()`: a parameter Go declares `bytes | string` is registered as `bytes`.
pub(crate) fn param_kind(f: &Func, j: usize) -> Kind {
    match f.params[j] {
        Kind::BYTES => Kind::BYTES | Kind::STRING,
        k => k,
    }
}

/// Go's `Param.Default()`: the default of a parameter whose value is a disjunction with one
/// default (`path`'s `os`).
pub(crate) fn param_default(f: &Func, j: usize) -> Option<Value> {
    let first = f.params.len().checked_sub(f.defaults.len())?;
    j.checked_sub(first)
        .and_then(|i| f.defaults.get(i))
        .map(const_value)
}

/// Go's `builtinParamLabels`: the labels all signatures give the builtin's positions; `None`
/// for a label at several. Also returns the first such ambiguous label.
fn builtin_param_labels(
    eng: &Engine,
    types: &[FuncType],
) -> (FxMap<Label, Option<usize>>, Option<Label>) {
    let mut by_label: FxMap<Label, Option<usize>> = FxMap::default();
    let mut ambiguous = None;
    for &t in types {
        let lit = eng.func_lit(t);
        for (pos, p) in lit.params.iter().filter(|p| p.positional).enumerate() {
            let Some(l) = p.label else { continue };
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
        }
    }
    (by_label, ambiguous)
}

impl Engine {
    /// Go's `Param.Value`: the kind of the parameter, or for `path`'s `os` the disjunction
    /// of its values with its default marked.
    pub(crate) fn param_value(&mut self, f: &Func, j: usize) -> Value {
        if j + 1 == f.params.len() && !f.choices.is_empty() {
            let def = param_default(f, j);
            let vals = f
                .choices
                .iter()
                .map(|c| {
                    let v = Value::str(c);
                    let marked = def.as_ref().is_some_and(|d| crate::value::scalar_eq(d, &v));
                    (v, marked)
                })
                .collect();
            return self.make_marked_disjunction(vals);
        }
        Value::Basic(param_kind(f, j))
    }

    /// Go's `matchBuiltinParamsWith`: the builtin position of each parameter of `x`, with
    /// the labels taken from `types`.
    pub(crate) fn match_builtin_params(
        &self,
        x: &FuncLit,
        n: usize,
        types: &[FuncType],
    ) -> Vec<Option<usize>> {
        self.builtin_slots(x, n, types).0
    }

    /// The matching slots and the labels already attached to the builtin.
    pub(crate) fn builtin_slots(
        &self,
        x: &FuncLit,
        n: usize,
        types: &[FuncType],
    ) -> (Vec<Option<usize>>, FxMap<Label, Option<usize>>) {
        let (by_label, _) = builtin_param_labels(self, types);
        let mut used = vec![false; n];
        let mut pos = 0;
        let slots = x
            .params
            .iter()
            .map(|p| {
                let j = if p.positional {
                    pos += 1;
                    Some(pos - 1)
                } else {
                    p.label.and_then(|l| by_label.get(&l).copied().flatten())
                };
                let j = j.filter(|&j| j < n && !used[j])?;
                used[j] = true;
                Some(j)
            })
            .collect();
        (slots, by_label)
    }

    /// Go's `checkBuiltinTightening`.
    pub(crate) fn check_builtin_tightening(
        &self,
        typ: &FuncLit,
        f: &Func,
        types: &[FuncType],
    ) -> Result<(), Arc<Bottom>> {
        let (by_label, _) = builtin_param_labels(self, types);
        let labels_known = !by_label.is_empty();
        let mut pending = false;
        let mut covered = vec![false; f.params.len()];
        let check_kind = |p: &crate::ir::FuncParam, i: usize| -> Result<(), Arc<Bottom>> {
            if let Some(k) = p.value.and_then(|x| self.static_kind(x))
                && !k.overlaps(param_kind(f, i))
            {
                return fail(Bottom::eval(format!(
                    "parameter {} of function type has kind {}, conflicting with kind {} of builtin {}",
                    i + 1,
                    k.name(),
                    param_kind(f, i).name(),
                    f.name
                )));
            }
            Ok(())
        };
        let mut pos = 0;
        for p in &typ.params {
            if !p.positional {
                if let Some(Some(j)) = p.label.and_then(|l| by_label.get(&l).copied())
                    && j < f.params.len()
                {
                    check_kind(p, j)?;
                    covered[j] = true;
                    continue;
                }
                if !labels_known {
                    pending = true;
                    continue;
                }
                if p.arc == ArcType::Optional {
                    continue;
                }
                return fail(Bottom::eval(format!(
                    "parameter {} of function type not allowed by builtin {}: no parameter of the builtin has this label",
                    p.label.map_or_else(String::new, |l| l.selector(&self.int)),
                    f.name
                )));
            }
            if pos >= f.params.len() {
                return fail(Bottom::eval(format!(
                    "function type has more positional parameters than builtin {}",
                    f.name
                )));
            }
            check_kind(p, pos)?;
            covered[pos] = true;
            pos += 1;
        }
        if !typ.open && !pending {
            for (i, c) in covered.iter().enumerate() {
                if !c && param_default(f, i).is_none() {
                    return fail(Bottom::eval(format!(
                        "builtin {} has more parameters than closed function type",
                        f.name
                    )));
                }
            }
        }
        if let Some(k) = typ.ret.and_then(|r| self.static_kind(r))
            && f.result != Kind::BOTTOM
            && !k.overlaps(f.result)
        {
            return fail(Bottom::eval(format!(
                "result of function type has kind {}, conflicting with result kind {} of builtin {}",
                k.name(),
                f.result.name(),
                f.name
            )));
        }
        Ok(())
    }

    /// Go's `staticKind`: the kind of a constraint that is literally a basic type.
    fn static_kind(&self, x: ExprId) -> Option<Kind> {
        match self.prog.ir(x) {
            crate::ir::Ir::Basic(k) => Some(*k),
            _ => None,
        }
    }

    /// Go's `checkBuiltinParamLabels`.
    fn check_builtin_param_labels(&self, types: &[FuncType]) -> Result<(), Arc<Bottom>> {
        if !types.is_empty() {
            let lits: Vec<FuncLit> = types.iter().map(|t| (*self.func_lit(*t)).clone()).collect();
            if let (Some(a), Some(b), pos) = positional_label_conflict(&lits) {
                return fail(Bottom::eval(format!(
                    "conflicting parameter labels {} and {} for positional parameter {}",
                    a.selector(&self.int),
                    b.selector(&self.int),
                    pos + 1
                )));
            }
        }
        match builtin_param_labels(self, types).1 {
            None => Ok(()),
            Some(l) => fail(Bottom::eval(format!(
                "ambiguous parameter label {} refers to multiple positions",
                l.selector(&self.int)
            ))),
        }
    }

    /// Go's `mergeBuiltinFunc`: builtin `b` with types `btypes` unified with the function
    /// value or type `f`. `None` for a conflict (`f` is a function value).
    pub(crate) fn merge_builtin_func(
        &mut self,
        b: FuncId,
        btypes: &Types,
        f: &FuncValue,
    ) -> Result<Option<Types>, Arc<Bottom>> {
        if !self.is_func_type(f) {
            return Ok(None);
        }
        let Some(func) = self.registry.func(b).cloned() else {
            return Ok(None);
        };
        let mut types: Vec<FuncType> = btypes.as_deref().cloned().unwrap_or_default();
        let mut added = false;
        let adds = std::iter::once(f.head).chain(f.types.iter().copied());
        for t in adds.collect::<Vec<_>>() {
            if types.contains(&t) {
                continue;
            }
            let tl = self.func_lit(t);
            self.check_builtin_tightening(&tl, &func, &types)?;
            for u in types.clone() {
                let ul = self.func_lit(u);
                self.check_func_type_meet(&tl, &ul)?;
                self.check_func_defaults_meet(t, u)?;
            }
            added = true;
            types.push(t);
        }
        if !added {
            return Ok(Some(btypes.clone()));
        }
        self.check_builtin_param_labels(&types)?;
        self.check_builtin_signatures(&func, &types)?;
        Ok(Some(Some(Arc::new(types))))
    }

    /// Go's `mergeBuiltins`: two occurrences of a builtin; `None` if they are distinct.
    pub(crate) fn merge_builtins(
        &mut self,
        (a, ta): (FuncId, &Types),
        (b, tb): (FuncId, &Types),
    ) -> Result<Option<Types>, Arc<Bottom>> {
        if a != b {
            return Ok(None);
        }
        let (Some(xa), Some(xb)) = (ta, tb) else {
            return Ok(Some(if tb.is_none() { ta.clone() } else { tb.clone() }));
        };
        if xa.is_empty() || xb.is_empty() {
            return Ok(Some(if xb.is_empty() {
                ta.clone()
            } else {
                tb.clone()
            }));
        }
        self.check_func_type_sets_meet(xa, xb)?;
        let types = crate::engine::funcsig::merge_func_types(xa, xb);
        self.check_builtin_param_labels(&types)?;
        let Some(func) = self.registry.func(a).cloned() else {
            return Ok(None);
        };
        self.check_builtin_signatures(&func, &types)?;
        Ok(Some(Some(Arc::new(types))))
    }

    /// Go's `checkBuiltinSignatures`.
    fn check_builtin_signatures(
        &mut self,
        f: &Func,
        types: &[FuncType],
    ) -> Result<(), Arc<Bottom>> {
        for &t in types {
            let tl = self.func_lit(t);
            self.check_builtin_tightening(&tl, f, types)?;
            for (k, j) in self
                .match_builtin_params(&tl, f.params.len(), types)
                .into_iter()
                .enumerate()
            {
                let (Some(j), Some(xd)) = (j, tl.params[k].default) else {
                    continue;
                };
                if let Some(d) = param_default(f, j) {
                    self.check_builtin_default_agrees(t.env, &tl, k, xd, d)?;
                }
            }
            self.check_builtin_admission(f, t, types)?;
        }
        Ok(())
    }

    /// Go's `checkBuiltinDefaultAgrees` and `defaultsConflict`: the default `xd` that
    /// signature `lit` declares for parameter `i` unified with the builtin's default `d`.
    fn check_builtin_default_agrees(
        &mut self,
        env: EnvId,
        lit: &FuncLit,
        i: usize,
        xd: ExprId,
        d: Value,
    ) -> Result<(), Arc<Bottom>> {
        if !self.default_resolvable(env, xd) {
            return Ok(());
        }
        let v = self.inline_vertex(env, &[(xd, env)]);
        self.store.vm(v).conjuncts.push(Conjunct {
            expr: ConjExpr::value(d),
            env: EnvId(0),
            close: CloseCtx::default(),
        });
        self.finalize(v);
        let v = self.store.deref(v);
        let Some(b) = self.store.v(v).err.clone() else {
            return Ok(());
        };
        if matches!(
            b.code,
            ErrCode::Incomplete | ErrCode::Cycle | ErrCode::StructuralCycle
        ) {
            return Ok(());
        }
        let name = func_param_name(&self.int, i, &lit.params[i]);
        fail(crate::engine::func::wrap_err(
            &b,
            self.prog.pos(xd),
            &format!("conflicting defaults for parameter {name}"),
        ))
    }

    /// Go's `checkBuiltinAdmission`.
    fn check_builtin_admission(
        &mut self,
        f: &Func,
        t: FuncType,
        types: &[FuncType],
    ) -> Result<(), Arc<Bottom>> {
        let tl = self.func_lit(t);
        for (k, j) in self
            .match_builtin_params(&tl, f.params.len(), types)
            .into_iter()
            .enumerate()
        {
            let (Some(j), Some(x)) = (j, tl.params[k].value) else {
                continue;
            };
            let pv = self.param_value(f, j);
            if !self.builtin_param_covers(&pv, t.env, x) {
                let msg = format!(
                    "parameter {} of builtin {} accepts {}, but its signature requires {}",
                    func_param_name(&self.int, k, &tl.params[k]),
                    f.name,
                    self.fmt_value(&pv),
                    self.constraint_string(Some(x))
                );
                return fail(self.admission_err(t.lit, None, msg));
            }
        }
        if let Some(ret) = tl.ret
            && f.result != Kind::BOTTOM
            && !self.builtin_result_covered(t.env, ret, f.result)
        {
            let msg = format!(
                "builtin {} returns {}, but its signature requires {}",
                f.name,
                self.fmt_value(&Value::Basic(f.result)),
                self.constraint_string(Some(ret))
            );
            return fail(self.admission_err(t.lit, None, msg));
        }
        Ok(())
    }

    /// Go's `bindBuiltinArgs`: the arguments of a call with labels, in positional order.
    pub(crate) fn bind_builtin_args(
        &self,
        f: &Func,
        types: &[FuncType],
        args: &[ExprId],
        labels: &[Option<Label>],
    ) -> Result<Vec<ExprId>, Bottom> {
        if types.is_empty() {
            return Err(Bottom::eval(format!(
                "labeled arguments are not supported for builtin {}: it declares no parameter names",
                f.name
            )));
        }
        let (by_label, _) = builtin_param_labels(self, types);
        let n = f.params.len();
        let mut bound: Vec<Option<ExprId>> = vec![None; n];
        let mut labeled = vec![false; n];
        let mut count = 0;
        let mut high = None;
        let mut next = 0;
        for (i, &arg) in args.iter().enumerate() {
            let label = labels.get(i).copied().flatten();
            let pos = match label {
                Some(l) => match by_label.get(&l) {
                    Some(&Some(p)) => p,
                    _ => {
                        return Err(Bottom::eval(format!(
                            "unknown argument {} in call to {}",
                            l.selector(&self.int),
                            f.name
                        )));
                    }
                },
                None => {
                    while next < n && bound[next].is_some() {
                        next += 1;
                    }
                    next
                }
            };
            if pos >= n {
                return Err(Bottom::eval(format!(
                    "too many arguments in call to {}",
                    f.name
                )));
            }
            if bound[pos].is_some() {
                let l = label.map_or_else(String::new, |l| l.selector(&self.int));
                let msg = if labeled[pos] {
                    format!("duplicate argument {l} in call to {}", f.name)
                } else {
                    format!(
                        "argument {l} provided by position and label in call to {}",
                        f.name
                    )
                };
                return Err(Bottom::eval(msg));
            }
            bound[pos] = Some(arg);
            labeled[pos] = label.is_some();
            count += 1;
            high = Some(high.map_or(pos, |h: usize| h.max(pos)));
        }
        if let Some(high) = high {
            for (i, b) in bound.iter().enumerate().take(high + 1) {
                if b.is_none() {
                    return Err(Bottom::eval(format!(
                        "missing argument {} in call to {}",
                        i + 1,
                        f.name
                    )));
                }
            }
        }
        Ok(bound.into_iter().take(count).flatten().collect())
    }
}
