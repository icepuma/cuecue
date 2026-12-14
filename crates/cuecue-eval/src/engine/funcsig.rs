//! Unifying function values and types (experiment `functions`): Go's
//! internal/core/adt/funcsig.go, `mergeFuncValues` and the signature checks it runs.

use std::sync::Arc;

use crate::engine::Engine;
use crate::engine::func::match_params;
use crate::error::{Bottom, ErrCode};
use crate::hash::FxSet;
use crate::ir::{ArcType, Clause, Comprehension, Decl, ExprId, FuncLit, FuncParam, Ir, ListElem};
use crate::label::Label;
use crate::store::{EnvId, VertexId};
use crate::value::{FuncType, FuncValue, Value, equal_args};

/// The outcome of unifying two function values: the merged value, an error, or `None` for a
/// plain conflict of distinct values (Go's `nil, nil`).
pub(crate) type Merged = Result<Option<FuncValue>, Arc<Bottom>>;

impl Engine {
    /// Go's `IsFuncType`: a signature without implementation.
    pub(crate) fn is_func_type(&self, v: &FuncValue) -> bool {
        self.func_lit(v.head).body.is_none()
    }

    /// Go's `mergeFuncValues`; `at` are the contexts (Go's `posInfo`) whose positions a
    /// conflict of implementations adds.
    pub(crate) fn merge_func_values(&mut self, a: &FuncValue, b: &FuncValue, at: &[u32]) -> Merged {
        let (la, lb) = (self.func_lit(a.head), self.func_lit(b.head));
        let composing = la.body.is_some() && lb.body.is_some();
        if composing && self.same_func(a.head, b.head) && equal_args(&a.args, &b.args) {
            self.check_func_type_sets_meet(&a.types, &b.types)?;
            let mut merged = a.clone();
            merged.types = merge_func_types(&a.types, &b.types);
            self.check_func_param_labels(&la, &merged.types)?;
            self.check_admission(a.head, &merged.types)?;
            return Ok(Some(merged));
        }
        if composing && (a.is_partial() || b.is_partial()) {
            return Ok(None);
        }
        if composing {
            // Go's `composeImplementations` is false: distinct implementations conflict.
            let why = if a.head.lit == b.head.lit {
                "the same function literal is closed over different values"
            } else {
                "each function literal is a distinct value"
            };
            // Go's `NewPosf(Pos(a.Fn), ..)`, `AddPosition(b.Fn)`, `AddClosedPositions`.
            let mut ps = vec![self.prog.pos(a.head.lit), self.prog.pos(b.head.lit)];
            for &d in at {
                self.def_positions(d, &mut ps);
            }
            return fail(
                Bottom::eval(format!("conflicting function implementations: {why}"))
                    .at_all(&ps)
                    .primary_if_placed(),
            );
        }
        let (prim, sec) = if la.body.is_none() && lb.body.is_some() {
            (b, a)
        } else {
            (a, b)
        };
        let prim_lit = self.func_lit(prim.head);
        let prim_is_type = prim_lit.body.is_none();
        if !prim_is_type && prim.is_partial() {
            return fail(Bottom::eval("cannot tighten a partially applied function"));
        }
        let head = prim.head;
        let mut types = prim.types.clone();
        let mut added = false;
        let adds = std::iter::once(sec.head).chain(sec.types.iter().copied());
        for t in adds.collect::<Vec<_>>() {
            if t == head || types.contains(&t) {
                continue;
            }
            let tl = self.func_lit(t);
            if tl.body.is_some()
                && (self.same_func(t, head)
                    || types.clone().into_iter().any(|u| self.same_func(t, u)))
            {
                continue;
            }
            if prim_is_type {
                self.check_func_type_meet(&tl, &prim_lit)?;
            } else if tl.body.is_some() {
                self.check_params_declared(&tl, &prim_lit, false, "function", "function")?;
                self.check_params_declared(&prim_lit, &tl, false, "function", "function")?;
            } else {
                self.check_func_tightening(&tl, &prim_lit)?;
            }
            self.check_func_defaults_meet(t, head)?;
            for u in types.clone() {
                let ul = self.func_lit(u);
                self.check_func_type_meet(&tl, &ul)?;
                self.check_func_defaults_meet(t, u)?;
            }
            added = true;
            types.push(t);
        }
        if !added {
            return Ok(Some(prim.clone()));
        }
        self.check_func_param_labels(&prim_lit, &types)?;
        self.check_admission(head, &types)?;
        let mut merged = prim.clone();
        merged.types = types;
        Ok(Some(merged))
    }

    /// Go's `checkAdmission`: declared compatibility between implementations and bodyless
    /// signatures (Go's `needsAdmission`, then `checkFuncAdmission`).
    fn check_admission(&mut self, head: FuncType, types: &[FuncType]) -> Result<(), Arc<Bottom>> {
        let mut imp = self.func_lit(head).body.is_some();
        let mut sig = false;
        for t in types {
            if self.func_lit(*t).body.is_some() {
                imp = true;
            } else {
                sig = true;
            }
        }
        if !(imp && sig) {
            return Ok(());
        }
        self.check_func_admission(head, types)
    }

    /// Go's `checkParamsDeclared`: every parameter of `x` is declared by `y`.
    fn check_params_declared(
        &self,
        x: &FuncLit,
        y: &FuncLit,
        by_label: bool,
        xd: &str,
        yd: &str,
    ) -> Result<(), Arc<Bottom>> {
        if let Some((a, b, pos)) = conflicting_positional_labels(x, y) {
            return fail(Bottom::eval(format!(
                "conflicting parameter labels {} and {} for positional parameter {} in {xd} and {yd}",
                a.selector(&self.int),
                b.selector(&self.int),
                pos + 1
            )));
        }
        let matches = match_params(x, y, by_label);
        for (i, p) in x.params.iter().enumerate() {
            if matches[i].is_some() || y.open || p.arc == ArcType::Optional || p.default.is_some() {
                continue;
            }
            return fail(Bottom::eval(match p.label {
                Some(l) => format!(
                    "parameter {} of {xd} not allowed by closed {yd}",
                    l.selector(&self.int)
                ),
                None => format!("{xd} has more positional parameters than closed {yd}"),
            }));
        }
        Ok(())
    }

    /// Go's `checkFuncTypeMeet`.
    pub(crate) fn check_func_type_meet(&self, x: &FuncLit, y: &FuncLit) -> Result<(), Arc<Bottom>> {
        self.check_params_declared(x, y, true, "function type", "function type")?;
        self.check_params_declared(y, x, true, "function type", "function type")
    }

    /// Go's `checkFuncTightening`: the function `val` may be tightened by the type `typ`.
    fn check_func_tightening(&self, typ: &FuncLit, val: &FuncLit) -> Result<(), Arc<Bottom>> {
        self.check_params_declared(typ, val, false, "function type", "function")?;
        if typ.open {
            return Ok(());
        }
        let Some(p) = self.extra_func_param(typ, val, &[]) else {
            return Ok(());
        };
        fail(Bottom::eval(match p.label {
            Some(l) => format!(
                "parameter {} of function not allowed by closed function type",
                l.selector(&self.int)
            ),
            None => "function has more positional parameters than closed function type".into(),
        }))
    }

    /// Go's `ExtraFuncParam`: a parameter of `val` that `typ` does not declare and that a
    /// call cannot omit.
    pub(crate) fn extra_func_param<'a>(
        &self,
        typ: &FuncLit,
        val: &'a FuncLit,
        val_types: &[FuncType],
    ) -> Option<&'a FuncParam> {
        let mut matched = vec![false; val.params.len()];
        for j in match_params(typ, val, false).into_iter().flatten() {
            matched[j] = true;
        }
        val.params.iter().enumerate().find_map(|(i, p)| {
            (!matched[i]
                && p.arc != ArcType::Optional
                && !self.func_param_has_default(val, val_types, i))
            .then_some(p)
        })
    }

    /// Go's `checkFuncParamLabels`.
    fn check_func_param_labels(
        &self,
        lit: &FuncLit,
        types: &[FuncType],
    ) -> Result<(), Arc<Bottom>> {
        let mut lits = vec![lit.clone()];
        lits.extend(types.iter().map(|t| (*self.func_lit(*t)).clone()));
        let (a, b, pos) = positional_label_conflict(&lits);
        if let (Some(a), Some(b)) = (a, b) {
            return fail(Bottom::eval(format!(
                "conflicting parameter labels {} and {} for positional parameter {}",
                a.selector(&self.int),
                b.selector(&self.int),
                pos + 1
            )));
        }
        let mut ambiguous = a;
        if lit.body.is_some()
            && let (_, Some(c)) = self.func_param_labels(lit, types)
        {
            ambiguous = Some(c);
        }
        match ambiguous {
            None => Ok(()),
            Some(l) => fail(Bottom::eval(format!(
                "ambiguous parameter label {} refers to multiple positions",
                l.selector(&self.int)
            ))),
        }
    }

    /// Go's `checkFuncTypeSetsMeet`.
    pub(crate) fn check_func_type_sets_meet(
        &mut self,
        a: &[FuncType],
        b: &[FuncType],
    ) -> Result<(), Arc<Bottom>> {
        for &x in a {
            for &y in b {
                if x == y {
                    continue;
                }
                let (xl, yl) = (self.func_lit(x), self.func_lit(y));
                self.check_func_type_meet(&xl, &yl)?;
                self.check_func_defaults_meet(x, y)?;
            }
        }
        Ok(())
    }

    /// Go's `checkFuncDefaultsMeet`: defaults declared for the same parameter by both
    /// signatures must unify.
    pub(crate) fn check_func_defaults_meet(
        &mut self,
        x: FuncType,
        y: FuncType,
    ) -> Result<(), Arc<Bottom>> {
        self.check_func_defaults_one_way(x, y)?;
        self.check_func_defaults_one_way(y, x)
    }

    fn check_func_defaults_one_way(&mut self, x: FuncType, y: FuncType) -> Result<(), Arc<Bottom>> {
        let (xl, yl) = (self.func_lit(x), self.func_lit(y));
        let matches = match_params(&xl, &yl, xl.body.is_none() && yl.body.is_none());
        for (i, j) in matches.into_iter().enumerate() {
            let Some(j) = j else { continue };
            let (Some(xd), Some(yd)) = (xl.params[i].default, yl.params[j].default) else {
                continue;
            };
            if !self.default_resolvable(x.env, xd) || !self.default_resolvable(y.env, yd) {
                continue;
            }
            let v = self.inline_vertex(x.env, &[(xd, x.env), (yd, y.env)]);
            self.finalize(v);
            let v = self.store.deref(v);
            let Some(b) = self.store.v(v).err.clone() else {
                continue;
            };
            if matches!(
                b.code,
                ErrCode::Incomplete | ErrCode::Cycle | ErrCode::StructuralCycle
            ) {
                continue;
            }
            let name = func_param_name(&self.int, i, &xl.params[i]);
            return fail(crate::engine::func::wrap_err(
                &b,
                self.prog.pos(xd),
                &format!("conflicting defaults for parameter {name}"),
            ));
        }
        Ok(())
    }

    /// Go's `defaultResolvable`: `x` evaluates in `env` to neither an error nor an
    /// incomplete value.
    pub(crate) fn default_resolvable(&mut self, env: EnvId, x: ExprId) -> bool {
        !matches!(self.eval_expr(x, env), Value::Bottom(_))
    }

    /// A fresh vertex holding the expressions `xs`, outside the configuration (Go's
    /// `newInlineVertex`).
    pub(crate) fn inline_vertex(&mut self, env: EnvId, xs: &[(ExprId, EnvId)]) -> VertexId {
        let site = self.store.env(env).vertex;
        let v = self.store.new_vertex(Label::index(0), Some(site));
        let vx = self.store.vm(v);
        vx.arc_type = ArcType::Member;
        vx.is_disjunct = true;
        for &(x, e) in xs {
            vx.conjuncts.push(crate::store::Conjunct {
                expr: crate::store::ConjExpr::Expr(x),
                env: e,
                close: crate::store::CloseCtx::default(),
            });
        }
        v
    }

    /// Go's `SameFunc`: the same literal, in equal environments or in environments that
    /// agree on everything the literal refers to outside itself.
    pub(crate) fn same_func(&mut self, x: FuncType, y: FuncType) -> bool {
        if x.lit != y.lit {
            return false;
        }
        if self.env_equal(x.env, y.env) {
            return true;
        }
        let lit = self.func_lit(x);
        let mut refs = Vec::new();
        if !walk_func_escapes(&self.prog, &lit, &mut refs) {
            return false;
        }
        refs.into_iter()
            .all(|(r, up)| self.same_capture(r, up, x.env, y.env))
    }

    /// Go's `Environment.Equal`: the same parent and the same vertex.
    pub(crate) fn env_equal(&self, a: EnvId, b: EnvId) -> bool {
        if a == b {
            return true;
        }
        let (ea, eb) = (self.store.env(a), self.store.env(b));
        ea.up == eb.up
            && self.store.deref(ea.vertex) == self.store.deref(eb.vertex)
            && ea.label == eb.label
    }

    /// Go's `sameCapture`: reference `r`, escaping `up` levels above the literal's
    /// environment, denotes the same value from `ex` and `ey`.
    fn same_capture(&mut self, r: ExprId, up: u32, ex: EnvId, ey: EnvId) -> bool {
        let (tx, ty) = (self.env_up(ex, up), self.env_up(ey, up));
        if let Ir::LabelRef { .. } = self.prog.ir(r) {
            return self.store.env(tx).label == self.store.env(ty).label;
        }
        let (Some(vx), Some(vy)) = (self.capture_value(r, tx), self.capture_value(r, ty)) else {
            return false;
        };
        let mut seen = FxSet::default();
        self.equal_data(&vx, &vy, &mut seen)
    }

    /// The value reference `r` denotes from the scope `env` it escapes to (Go builds the
    /// reference anew with the escaping up count and runs `evalConstraint`).
    fn capture_value(&mut self, r: ExprId, env: EnvId) -> Option<Value> {
        let pos = self.prog.pos(r);
        let w = match self.prog.ir(r).clone() {
            Ir::FieldRef { label, .. } => {
                let p = self.store.env(env).vertex;
                self.lookup(p, label, pos, None).ok()?
            }
            Ir::LetRef { id, .. } => {
                let x = self.prog.let_expr(id);
                if matches!(
                    self.prog.ir(x),
                    Ir::SelfRef | Ir::FieldRef { .. } | Ir::ValueRef { .. } | Ir::Import(_)
                ) {
                    self.resolve(x, env).ok()??
                } else {
                    self.let_vertex(env, id)
                }
            }
            Ir::ValueRef { .. } => {
                let x = *self.store.env(env);
                match x.label {
                    Some(l) => self.lookup(x.vertex, l, pos, None).ok()?,
                    None => x.vertex,
                }
            }
            _ => return None,
        };
        self.finalize(w);
        let w = self.store.deref(w);
        if self.store.v(w).err.is_some() {
            return None;
        }
        Some(self.value_of(w))
    }

    /// Go's `equalData`: the same value, or equal data that behaves the same under any
    /// further unification.
    fn equal_data(&mut self, x: &Value, y: &Value, seen: &mut FxSet<(VertexId, VertexId)>) -> bool {
        match (x, y) {
            (Value::Vertex(a), Value::Vertex(b)) => {
                let (a, b) = (self.store.deref(*a), self.store.deref(*b));
                if a == b || !seen.insert((a, b)) {
                    return true;
                }
                self.equal_data_vertices(a, b, seen)
            }
            (Value::Fn(a), Value::Fn(b)) => self.equal_func_values(a, b),
            (Value::Func(a, ta), Value::Func(b, tb)) => {
                a == b && crate::value::equal_builtin_types(ta.as_deref(), tb.as_deref())
            }
            (Value::Null | Value::Bool(_) | Value::Num(_) | Value::Str(_) | Value::Bytes(_), _) => {
                y.is_concrete_scalar()
                    && x.scalar_kind() == y.scalar_kind()
                    && crate::value::scalar_eq(x, y)
            }
            _ => false,
        }
    }

    fn equal_data_vertices(
        &mut self,
        a: VertexId,
        b: VertexId,
        seen: &mut FxSet<(VertexId, VertexId)>,
    ) -> bool {
        let closed = |x: &crate::store::Vertex| {
            let al = x.allowed();
            !al.is_empty() && al.iter().all(|g| !g.open)
        };
        let (xa, xb) = (self.store.v(a), self.store.v(b));
        if xa.is_struct && !xa.is_list {
            if !xb.is_struct || xb.is_list || closed(xa) != closed(xb) {
                return false;
            }
        } else if xa.is_list {
            if !xb.is_list || xa.list_open || xb.list_open {
                return false;
            }
        } else {
            return false;
        }
        if !xa.patterns().is_empty() || !xb.patterns().is_empty() {
            return false;
        }
        let (aa, ab) = (self.store.v(a).arcs.clone(), self.store.v(b).arcs.clone());
        if aa.len() != ab.len() {
            return false;
        }
        for x in aa {
            let (label, at) = (self.store.v(x).label, self.store.v(x).arc_type);
            let Some(y) = ab.iter().copied().find(|&y| self.store.v(y).label == label) else {
                return false;
            };
            // Go's `IsRegular`: a string or an index label.
            if at != ArcType::Member
                || !label.is_data()
                || self.store.v(y).arc_type != ArcType::Member
            {
                return false;
            }
            self.finalize(x);
            self.finalize(y);
            let (vx, vy) = (self.value_of(x), self.value_of(y));
            if !self.equal_data(&vx, &vy, seen) {
                return false;
            }
        }
        true
    }

    /// Go's `equalFuncValues`: the same function value, regardless of the order in which
    /// its signatures were unified.
    pub(crate) fn equal_func_values(&mut self, x: &FuncValue, y: &FuncValue) -> bool {
        if self.same_func(x.head, y.head) {
            return equal_func_types(&x.types, &y.types) && equal_args(&x.args, &y.args);
        }
        if self.is_func_type(x)
            || self.is_func_type(y)
            || x.types.len() != y.types.len()
            || x.is_partial()
            || y.is_partial()
        {
            return false;
        }
        x.signatures().all(|t| self.has_func(y, t)) && y.signatures().all(|t| self.has_func(x, t))
    }

    /// A bodyless signature is identified by its literal and environment.
    /// Implementations may also match through equal captured values.
    pub(crate) fn has_func(&mut self, v: &FuncValue, t: FuncType) -> bool {
        if self.func_lit(t).body.is_none() {
            v.signatures().any(|u| u == t)
        } else {
            v.signatures().any(|u| self.same_func(u, t))
        }
    }
}

/// A failed check.
pub(crate) fn fail<T>(b: Bottom) -> Result<T, Arc<Bottom>> {
    Err(b.arc())
}

/// Go's `funcParamName`.
pub(crate) fn func_param_name(int: &crate::label::Interner, i: usize, p: &FuncParam) -> String {
    match (p.label, p.local) {
        (Some(l), _) | (None, Some(l)) => l.selector(int),
        _ => (i + 1).to_string(),
    }
}

/// Go's `conflictingPositionalLabels`: the first positional ordinal two signatures label
/// differently.
fn conflicting_positional_labels(x: &FuncLit, y: &FuncLit) -> Option<(Label, Label, usize)> {
    let xs = x.params.iter().filter(|p| p.positional);
    let ys = y.params.iter().filter(|p| p.positional);
    for (pos, (a, b)) in xs.zip(ys).enumerate() {
        if let (Some(a), Some(b)) = (a.label, b.label)
            && a != b
        {
            return Some((a, b, pos));
        }
    }
    None
}

/// Go's `funcPositionalLabelConflict` over a function and its signatures.
pub(crate) fn positional_label_conflict(lits: &[FuncLit]) -> (Option<Label>, Option<Label>, usize) {
    let mut by_label: crate::hash::FxMap<Label, usize> = crate::hash::FxMap::default();
    let mut by_pos: crate::hash::FxMap<usize, Label> = crate::hash::FxMap::default();
    let (mut ca, mut cb, mut cp) = (None, None, 0);
    for x in lits {
        for (pos, p) in x.params.iter().filter(|p| p.positional).enumerate() {
            let Some(l) = p.label else { continue };
            match by_label.get(&l) {
                Some(&prev) if prev != pos => {
                    if ca.is_none() {
                        ca = Some(l);
                    }
                }
                Some(_) => {}
                None => {
                    by_label.insert(l, pos);
                }
            }
            match by_pos.get(&pos) {
                Some(&prev) if prev != l => {
                    if ca.is_none() {
                        ca = Some(prev);
                        cb = Some(l);
                        cp = pos;
                    }
                }
                Some(_) => {}
                None => {
                    by_pos.insert(pos, l);
                }
            }
        }
    }
    (ca, cb, cp)
}

/// Go's `mergeFuncTypes`: the union, in order of `a`.
pub(crate) fn merge_func_types(a: &[FuncType], b: &[FuncType]) -> Vec<FuncType> {
    let mut out = a.to_vec();
    for t in b {
        if !out.contains(t) {
            out.push(*t);
        }
    }
    out
}

/// Go's `equalFuncTypes`: the same set.
pub(crate) fn equal_func_types(a: &[FuncType], b: &[FuncType]) -> bool {
    a.len() == b.len() && a.iter().all(|t| b.contains(t))
}

/// Go's `walkFuncEscapes`: collects the references by which `lit` escapes to its
/// environment, with the number of levels above the literal's environment they go.
/// Returns false for a construct it does not model.
fn walk_func_escapes(
    prog: &crate::ir::Program,
    lit: &FuncLit,
    out: &mut Vec<(ExprId, u32)>,
) -> bool {
    for p in &lit.params {
        if !walk_opt(prog, p.value, 0, out) || !walk_opt(prog, p.default, 0, out) {
            return false;
        }
    }
    walk_opt(prog, lit.ret, 0, out) && walk_opt(prog, lit.body, 1, out)
}

fn walk_opt(
    prog: &crate::ir::Program,
    x: Option<ExprId>,
    depth: u32,
    out: &mut Vec<(ExprId, u32)>,
) -> bool {
    x.is_none_or(|x| walk_escapes(prog, x, depth, out))
}

/// Go's `walkEscapes`.
fn walk_escapes(
    prog: &crate::ir::Program,
    x: ExprId,
    depth: u32,
    out: &mut Vec<(ExprId, u32)>,
) -> bool {
    let mut r = |up: u32| {
        if up >= depth {
            out.push((x, up - depth));
        }
        true
    };
    let walk = |xs: &[ExprId], out: &mut Vec<(ExprId, u32)>| {
        xs.iter().all(|&e| walk_escapes(prog, e, depth, out))
    };
    match prog.ir(x) {
        Ir::Import(_) => true,
        Ir::FieldRef { up, .. }
        | Ir::LetRef { up, .. }
        | Ir::LabelRef { up }
        | Ir::ValueRef { up, .. } => r(*up),
        Ir::Selector { x, .. } => walk(&[*x], out),
        Ir::Index { x, index } => walk(&[*x, *index], out),
        Ir::Slice { x, lo, hi } => {
            walk(&[*x], out) && walk_opt(prog, *lo, depth, out) && walk_opt(prog, *hi, depth, out)
        }
        Ir::Bound { x, .. } | Ir::Unary { x, .. } | Ir::Open(x) => walk(&[*x], out),
        Ir::Binary { x, y, .. } | Ir::Unify(x, y) => walk(&[*x, *y], out),
        Ir::Interpolation { exprs, .. } => walk(exprs, out),
        Ir::Disjunction { elems, .. } => elems
            .iter()
            .all(|(e, _)| walk_escapes(prog, *e, depth, out)),
        Ir::Call { func, args, .. } => walk(&[*func], out) && walk(args, out),
        Ir::List { elems, rest, .. } => {
            for el in elems {
                let ok = match el {
                    ListElem::Vertex(_) => true,
                    ListElem::Expr(e) => walk_escapes(prog, *e, depth + 1, out),
                    ListElem::Comprehension(c) => walk_comprehension(prog, c, depth + 1, out),
                };
                if !ok {
                    return false;
                }
            }
            walk_opt(prog, rest.flatten(), depth + 1, out)
        }
        Ir::Struct(id) => {
            for d in &prog.strukt(*id).decls {
                let ok = match d {
                    Decl::Field { value, .. } => walk_escapes(prog, *value, depth + 1, out),
                    Decl::Dynamic { key, value, .. } | Decl::Pattern { filter: key, value } => {
                        walk_escapes(prog, *key, depth + 1, out)
                            && walk_escapes(prog, *value, depth + 1, out)
                    }
                    Decl::Embed(e) => walk_escapes(prog, *e, depth + 1, out),
                    Decl::Ellipsis => true,
                    Decl::Comprehension(c) => walk_comprehension(prog, c, depth + 1, out),
                };
                if !ok {
                    return false;
                }
            }
            // The lets of a struct literal are fields of its scope (Go's `LetField`).
            prog.struct_lets(*id)
                .iter()
                .all(|&(_, l)| walk_escapes(prog, prog.let_expr(l), depth + 1, out))
        }
        Ir::Func(f) => {
            let f: Arc<FuncLit> = f.clone();
            f.params.iter().all(|p| {
                walk_opt(prog, p.value, depth, out) && walk_opt(prog, p.default, depth, out)
            }) && walk_opt(prog, f.ret, depth, out)
                && walk_opt(prog, f.body, depth + 1, out)
        }
        Ir::Outer { .. } | Ir::SelfRef => false,
        Ir::Vertex(_)
        | Ir::Top
        | Ir::NoShare
        | Ir::Bottom(_)
        | Ir::Null
        | Ir::Bool(_)
        | Ir::Num(_)
        | Ir::Str(_)
        | Ir::Bytes(_)
        | Ir::Basic(_)
        | Ir::Builtin(_) => true,
    }
}

/// Go's `walkComprehension`.
fn walk_comprehension(
    prog: &crate::ir::Program,
    c: &Comprehension,
    mut depth: u32,
    out: &mut Vec<(ExprId, u32)>,
) -> bool {
    if let Some(fb) = c.fallback
        && !walk_escapes(prog, fb, depth, out)
    {
        return false;
    }
    for cl in &c.clauses {
        match cl {
            Clause::For { src, .. } => {
                if !walk_escapes(prog, *src, depth, out) {
                    return false;
                }
                depth += 1;
            }
            // Go cannot prove closure equivalence through a try clause.
            Clause::Try { .. } => return false,
            Clause::Let { expr, .. } => {
                if !walk_escapes(prog, *expr, depth, out) {
                    return false;
                }
                depth += 1;
            }
            Clause::If(x, _) => {
                if !walk_escapes(prog, *x, depth, out) {
                    return false;
                }
            }
        }
    }
    walk_escapes(prog, c.body, depth, out)
}
