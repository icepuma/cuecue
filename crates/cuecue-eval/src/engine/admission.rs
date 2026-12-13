//! Declared compatibility of function implementations with signatures (experiment
//! `functions`): Go's `checkFuncAdmission`, `checkEntitlement` and the coverage relation
//! `covers`/`admits` they share (internal/core/adt/funcsig.go).
//!
//! Incompatibility is established from complete evidence only: a constraint that does not
//! evaluate to a complete value, or a comparison no rule decides, admits.

use std::sync::Arc;

use crate::engine::Engine;
use crate::engine::func::match_params;
use crate::engine::funcsig::{fail, func_param_name};
use crate::error::Bottom;
use crate::hash::{FxMap, FxSet};
use crate::ir::{ArcType, Clause, Comprehension, Decl, ExprId, FuncLit, Ir, ListElem, StructId};
use crate::kind::Kind;
use crate::label::Label;
use crate::store::{ConjExpr, EnvId, Status, VertexId};
use crate::value::{FuncType, FuncValue, Value};

/// Go's `maxFuncTypeDepth`.
const MAX_FUNC_TYPE_DEPTH: u32 = 8;

/// An evaluated constraint, as Go's `Unwrap` of the finalized vertex shows it.
#[derive(Clone, Debug)]
pub(crate) enum A {
    Top,
    Basic(Kind),
    /// A concrete scalar, function or builtin.
    Scalar(Value),
    /// A disjunction, with its vertex.
    Disj(VertexId, Vec<A>),
    /// A struct or list.
    Comp(VertexId),
    /// A kind restricted further by bounds or validators (Go's `BoundValue`,
    /// `BuiltinValidator` or `Conjunction`).
    Cons(VertexId, Kind, Vec<Value>),
    Bottom,
}

/// What one outermost comparison has established (Go's `admissionMemo` and the
/// function-type comparison state).
#[derive(Clone, Debug, Default)]
pub(crate) struct Admission {
    pairs: FxMap<(VertexId, VertexId), bool>,
    inhabited: FxMap<VertexId, bool>,
    fn_pairs: FxMap<(FuncType, FuncType), bool>,
    fn_active: FxSet<(ExprId, ExprId)>,
    fn_depth: u32,
}

impl Engine {
    /// Go's `checkFuncAdmission`.
    pub(crate) fn check_func_admission(
        &mut self,
        head: FuncType,
        types: &[FuncType],
    ) -> Result<(), Arc<Bottom>> {
        for &sig in types {
            if self.func_lit(sig).body.is_some() {
                continue;
            }
            if self.func_lit(head).body.is_some() {
                self.check_declared(sig, head, types)?;
            }
            for &imp in types {
                if self.func_lit(imp).body.is_some() {
                    self.check_declared(sig, imp, types)?;
                }
            }
        }
        Ok(())
    }

    /// Go's `checkDeclared`.
    fn check_declared(
        &mut self,
        sig: FuncType,
        imp: FuncType,
        types: &[FuncType],
    ) -> Result<(), Arc<Bottom>> {
        let (sl, il) = (self.func_lit(sig), self.func_lit(imp));
        for (i, j) in self
            .match_params_to_value(&sl, &il, types)
            .into_iter()
            .enumerate()
        {
            let Some(j) = j else { continue };
            let (sp, ip) = (&sl.params[i], &il.params[j]);
            if !self.covers(imp.env, ip.value, sig.env, sp.value) {
                let msg = format!(
                    "parameter {} of function accepts {}, but its signature requires {}",
                    func_param_name(&self.int, i, sp),
                    self.constraint_string(ip.value),
                    self.constraint_string(sp.value)
                );
                return fail(self.admission_err(imp.lit, Some(sig.lit), msg));
            }
        }
        if !self.covers(sig.env, sl.ret, imp.env, il.ret) {
            let msg = format!(
                "function returns {}, but its signature requires {}",
                self.constraint_string(il.ret),
                self.constraint_string(sl.ret)
            );
            return fail(self.admission_err(imp.lit, Some(sig.lit), msg));
        }
        Ok(())
    }

    /// Go's `admissionErr`: at the implementation's signature, then the bodyless one.
    pub(crate) fn admission_err(&self, imp: ExprId, sig: Option<ExprId>, msg: String) -> Bottom {
        let mut b = Bottom::eval(msg).at(self.prog.pos(imp));
        if let Some(s) = sig {
            b = b.at(self.prog.pos(s));
        }
        let mut b = b.primary();
        b.path = None;
        b
    }

    /// Go's `constraintString`.
    pub(crate) fn constraint_string(&mut self, x: Option<ExprId>) -> String {
        x.map_or_else(|| "_".to_owned(), |x| self.fmt_expr(x))
    }

    /// Go's `covers`: constraint `a` admits every value constraint `b` admits.
    pub(crate) fn covers(
        &mut self,
        enva: EnvId,
        a: Option<ExprId>,
        envb: EnvId,
        b: Option<ExprId>,
    ) -> bool {
        let Some(a) = a else { return true };
        if let Some(k) = self.kind_only_constraint(a) {
            return self.kind_covers(k, envb, b);
        }
        let Some(va) = self.eval_constraint(enva, a) else {
            return true;
        };
        let vb = match b {
            None => A::Top,
            Some(b) => match self.eval_constraint(envb, b) {
                Some(v) => v,
                None => return true,
            },
        };
        self.admits(&va, &vb)
    }

    /// Go's `kindCovers`.
    fn kind_covers(&mut self, k: Kind, env: EnvId, b: Option<ExprId>) -> bool {
        if k == Kind::TOP {
            return true;
        }
        let Some(b) = b else { return false };
        if let Some(kb) = self.kind_only_constraint(b) {
            return kb.leq(k);
        }
        match self.eval_constraint(env, b) {
            None => true,
            Some(v) => self.admits(&kind_value(k), &v),
        }
    }

    /// Go's `builtinParamCovers`: the builtin parameter value `pv` admits every value the
    /// signature constraint `x` in `env` admits.
    pub(crate) fn builtin_param_covers(&mut self, pv: &Value, env: EnvId, x: ExprId) -> bool {
        let a = self.unwrap_value(pv);
        if let Some(k) = self.kind_only_constraint(x) {
            return self.admits(&a, &kind_value(k));
        }
        match self.eval_constraint(env, x) {
            None => true,
            Some(v) => self.admits(&a, &v),
        }
    }

    /// Go's `builtinResultCovered`: the signature result `ret` in `env` admits every value
    /// of the builtin's declared result, of kind `k`.
    pub(crate) fn builtin_result_covered(&mut self, env: EnvId, ret: ExprId, k: Kind) -> bool {
        if let Some(kr) = self.kind_only_constraint(ret) {
            return k.leq(kr);
        }
        let Some(v) = self.eval_constraint(env, ret) else {
            return true;
        };
        match &v {
            A::Top => true,
            A::Basic(kb) => k.leq(*kb),
            A::Comp(_) => {
                let kv = self.a_kind(&v);
                k.leq(kv)
            }
            _ => self.admits(&v, &kind_value(k)),
        }
    }

    /// Go's `kindOnlyConstraint`.
    pub(crate) fn kind_only_constraint(&self, x: ExprId) -> Option<Kind> {
        match self.prog.ir(x) {
            Ir::Basic(k) => Some(*k),
            Ir::Top => Some(Kind::TOP),
            Ir::Disjunction { elems, .. } => {
                let mut k = Kind::BOTTOM;
                for (e, def) in elems {
                    if *def {
                        return None;
                    }
                    k = k | self.kind_only_constraint(*e)?;
                }
                Some(k)
            }
            Ir::List { elems, rest, .. } if elems.is_empty() => match rest {
                Some(None) => Some(Kind::LIST),
                Some(Some(t)) => match self.prog.ir(*t) {
                    Ir::Top => Some(Kind::LIST),
                    Ir::Basic(k) if *k == Kind::TOP => Some(Kind::LIST),
                    _ => None,
                },
                None => None,
            },
            Ir::Struct(id) => {
                let ds = &self.prog.strukt(*id).decls;
                (ds.len() == 1 && matches!(ds[0], Decl::Ellipsis)).then_some(Kind::STRUCT)
            }
            _ => None,
        }
    }

    /// Go's `evalConstraint`: `x` in `env` as a complete value, or `None` when it is in
    /// error or refers to a value that may still be refined (`pendingConstraint`).
    pub(crate) fn eval_constraint(&mut self, env: EnvId, x: ExprId) -> Option<A> {
        if self.pending_at(env, x, &mut FxSet::default()) {
            return None;
        }
        let v = self.inline_vertex(env, &[(x, env)]);
        self.finalize(v);
        let v = self.store.deref(v);
        if self.store.v(v).err.is_some() {
            return None;
        }
        Some(self.unwrap_vertex(v))
    }

    /// Go's `pendingAt` (`pendingConstraint`): whether `x` in `env` refers to a value that
    /// may still be refined, such as by a comprehension whose condition depends on the
    /// function value being formed. The expressions of a struct or list literal, or of a
    /// function body, are inspected in a scope of an empty vertex, so that only references
    /// escaping it resolve; a comprehension in a literal counts as pending.
    fn pending_at(&mut self, env: EnvId, x: ExprId, seen: &mut FxSet<VertexId>) -> bool {
        match self.prog.ir(x).clone() {
            Ir::Vertex(w) => self.unsettled(w, seen),
            Ir::LetRef { up, id } => {
                // Go resolves the let to its vertex and inspects its conjunct: the let's
                // expression in its scope.
                let env = self.env_up(env, up);
                self.pending_at(env, self.prog.let_expr(id), seen)
            }
            Ir::FieldRef { .. }
            | Ir::ValueRef { .. }
            | Ir::SelfRef
            | Ir::Import(_)
            | Ir::Selector { .. }
            | Ir::Index { .. } => match self.resolve(x, env) {
                Ok(Some(v)) => self.unsettled(v, seen),
                _ => false,
            },
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) => {
                self.pending_at(env, x, seen) || self.pending_at(env, y, seen)
            }
            Ir::Unary { x, .. } | Ir::Bound { x, .. } | Ir::Open(x) => {
                self.pending_at(env, x, seen)
            }
            Ir::Interpolation { exprs, .. } => exprs.iter().any(|&e| self.pending_at(env, e, seen)),
            Ir::Slice { x, lo, hi } => [Some(x), lo, hi]
                .into_iter()
                .flatten()
                .any(|e| self.pending_at(env, e, seen)),
            Ir::Disjunction { elems, .. } => {
                elems.iter().any(|&(e, _)| self.pending_at(env, e, seen))
            }
            Ir::Call { func, args, .. } => {
                self.pending_at(env, func, seen)
                    || args.iter().any(|&a| self.pending_at(env, a, seen))
            }
            Ir::Struct(id) => {
                let inner = self.empty_scope(env);
                for d in self.prog.strukt(id).decls.clone() {
                    let es = match d {
                        Decl::Field { value, .. } => vec![value],
                        Decl::Dynamic { key, value, .. } => vec![key, value],
                        Decl::Pattern { filter, value } => vec![filter, value],
                        Decl::Embed(e) => vec![e],
                        Decl::Ellipsis => Vec::new(),
                        Decl::Comprehension(_) => return true,
                    };
                    if es.into_iter().any(|e| self.pending_at(inner, e, seen)) {
                        return true;
                    }
                }
                false
            }
            Ir::List { elems, rest, .. } => {
                let inner = self.empty_scope(env);
                for el in elems {
                    match el {
                        ListElem::Vertex(w) => {
                            if self.unsettled(w, seen) {
                                return true;
                            }
                        }
                        ListElem::Comprehension(_) => return true,
                        ListElem::Expr(e) => {
                            if self.pending_at(inner, e, seen) {
                                return true;
                            }
                        }
                    }
                }
                rest.flatten()
                    .is_some_and(|e| self.pending_at(inner, e, seen))
            }
            Ir::Func(f) => {
                for p in &f.params {
                    if [p.value, p.default]
                        .into_iter()
                        .flatten()
                        .any(|e| self.pending_at(env, e, seen))
                    {
                        return true;
                    }
                }
                if f.ret.is_some_and(|r| self.pending_at(env, r, seen)) {
                    return true;
                }
                f.body.is_some_and(|b| {
                    let inner = self.empty_scope(env);
                    self.pending_at(inner, b, seen)
                })
            }
            _ => false,
        }
    }

    /// A scope below `env` whose vertex is empty (Go's `&Environment{Up: env, Vertex:
    /// &Vertex{}}`).
    fn empty_scope(&mut self, env: EnvId) -> EnvId {
        let v = self.store.new_vertex(crate::label::Label::index(0), None);
        let vx = self.store.vm(v);
        vx.arc_type = ArcType::Member;
        vx.status = Status::Final;
        self.new_env(Some(env), v)
    }

    /// Go's `unsettled`: whether the value of `v` may still be refined: it is not final, and
    /// conjuncts may still be added to it (`conjunctsKnown`) or one of its conjuncts refers
    /// to such a value.
    fn unsettled(&mut self, v: VertexId, seen: &mut FxSet<VertexId>) -> bool {
        let v = self.store.deref(v);
        if self.store.v(v).status == Status::Final || !seen.insert(v) {
            return false;
        }
        if !self.conjuncts_known(v) {
            return true;
        }
        let cs: Vec<(ExprId, EnvId)> = (self.store.v(v).conjuncts.iter())
            .filter_map(|c| match c.expr {
                ConjExpr::Expr(e) => Some((e, c.env)),
                ConjExpr::Value(..) => None,
            })
            .collect();
        cs.into_iter().any(|(e, env)| self.pending_at(env, e, seen))
    }

    /// Go's `conjunctsKnown`: no comprehension of an ancestor of `v` still being evaluated
    /// may add conjuncts to it (Go's parent tasks, and its parent's `fieldConjunctsKnown`).
    fn conjuncts_known(&self, v: VertexId) -> bool {
        let mut w = self.store.v(v).parent;
        while let Some(x) = w {
            let vx = self.store.v(x);
            if vx.status != Status::Final
                && vx
                    .extra
                    .as_ref()
                    .is_some_and(|e| !e.comps_active.is_empty())
            {
                return false;
            }
            w = vx.parent;
        }
        true
    }

    /// Go's `Unwrap` of a finalized vertex, as the comparison sees it.
    fn unwrap_vertex(&mut self, v: VertexId) -> A {
        let v = self.store.deref(v);
        let x = self.store.v(v);
        if x.err.is_some() {
            return A::Bottom;
        }
        if x.is_disjunction {
            let ds: Vec<Value> = x.disjuncts().iter().map(|d| d.value.clone()).collect();
            let elems = ds.iter().map(|d| self.unwrap_value(d)).collect();
            return A::Disj(v, elems);
        }
        if x.is_struct || x.is_list {
            return A::Comp(v);
        }
        if let Some(s) = x.scalar.clone() {
            return A::Scalar(s);
        }
        let cs: Vec<Value> = x.constraints().iter().map(|(c, _)| c.clone()).collect();
        if cs.is_empty() {
            return kind_value(x.kind);
        }
        A::Cons(v, x.kind, cs)
    }

    pub(crate) fn unwrap_value(&mut self, v: &Value) -> A {
        match v {
            Value::Vertex(w) => {
                self.finalize(*w);
                self.unwrap_vertex(*w)
            }
            Value::Top => A::Top,
            Value::Basic(k) => kind_value(*k),
            Value::Bottom(_) => A::Bottom,
            Value::Bound(..) | Value::Validator(_) => {
                let k = self.constraint_kind(v);
                let w = self.values_vertex(std::slice::from_ref(v));
                A::Cons(w, k, vec![v.clone()])
            }
            s => A::Scalar(s.clone()),
        }
    }

    /// A finalized vertex holding the values `vs` (Go's `newInlineVertex` of root
    /// conjuncts).
    pub(crate) fn values_vertex(&mut self, vs: &[Value]) -> VertexId {
        let v = self.store.new_vertex(crate::label::Label::index(0), None);
        let vx = self.store.vm(v);
        vx.arc_type = ArcType::Member;
        vx.is_disjunct = true;
        for x in vs {
            vx.conjuncts.push(crate::store::Conjunct {
                expr: ConjExpr::value(x.clone()),
                env: crate::store::EnvId(0),
                close: crate::store::CloseCtx::default(),
            });
        }
        self.finalize(v);
        v
    }

    pub(crate) fn a_kind(&mut self, a: &A) -> Kind {
        match a {
            A::Top => Kind::TOP,
            A::Basic(k) | A::Cons(_, k, _) => *k,
            A::Scalar(s) => s.scalar_kind(),
            A::Disj(_, ds) => {
                let ds = ds.clone();
                ds.iter().fold(Kind::BOTTOM, |k, d| k | self.a_kind(d))
            }
            A::Comp(v) => {
                if self.store.v(*v).is_list {
                    Kind::LIST
                } else {
                    Kind::STRUCT
                }
            }
            A::Bottom => Kind::BOTTOM,
        }
    }

    /// The value `a` stands for, to unify.
    pub(crate) fn a_value(a: &A) -> Value {
        match a {
            A::Top => Value::Top,
            A::Basic(k) => Value::Basic(*k),
            A::Scalar(s) => s.clone(),
            A::Disj(v, _) | A::Comp(v) | A::Cons(v, ..) => Value::Vertex(*v),
            A::Bottom => Value::bottom(Bottom::eval("bottom")),
        }
    }

    /// Go's `admits`: `a` subsumes `b`, unless a proof shows otherwise.
    pub(crate) fn admits(&mut self, a: &A, b: &A) -> bool {
        let outer = self.admission.is_none();
        if outer {
            self.admission = Some(Box::default());
        }
        let r = !self.refutes(a, b);
        if outer {
            self.admission = None;
        }
        r
    }

    pub(crate) fn memo(&mut self) -> &mut Admission {
        self.admission.get_or_insert_with(Box::default)
    }

    /// Go's `refutes`.
    fn refutes(&mut self, a: &A, b: &A) -> bool {
        match b {
            A::Bottom => return false,
            A::Disj(_, ds) => {
                let ds = ds.clone();
                return ds.iter().any(|d| self.refutes(a, d));
            }
            _ => {}
        }
        let (ka, kb) = (self.a_kind(a), self.a_kind(b));
        let k = kb.minus(ka);
        if !k.is_bottom() && self.admits_kind(b, k) {
            return true;
        }
        match (a, b) {
            (A::Top | A::Basic(_), _) => false,
            (A::Scalar(Value::Fn(x)), A::Scalar(Value::Fn(y))) => {
                let (ok, decided) = self.func_type_admits(x, y);
                decided && !ok
            }
            (A::Scalar(Value::Fn(_)), _) => false,
            (A::Comp(x), A::Comp(y)) => self.refutes_composite(*x, *y),
            (A::Comp(_), _) => false,
            (_, A::Comp(_)) => false,
            _ => {
                if Self::a_equal(a, b) {
                    return false;
                }
                self.refutes_by_witness(a, b)
            }
        }
    }

    fn a_equal(a: &A, b: &A) -> bool {
        match (a, b) {
            (A::Scalar(x), A::Scalar(y)) => {
                x.scalar_kind() == y.scalar_kind() && crate::value::scalar_eq(x, y)
            }
            (A::Cons(x, ..), A::Cons(y, ..)) | (A::Disj(x, _), A::Disj(y, _)) => x == y,
            _ => false,
        }
    }

    /// Go's `admitsKind`: `b` admits some value of one of the kinds `ks`.
    pub(crate) fn admits_kind(&mut self, b: &A, ks: Kind) -> bool {
        match b {
            A::Top | A::Basic(_) | A::Scalar(Value::Fn(_) | Value::Func(..)) => return true,
            A::Comp(v) => return self.inhabited(*v),
            A::Disj(_, ds) => {
                let ds = ds.clone();
                return ds.iter().any(|d| {
                    let dk = self.a_kind(d) & ks;
                    !dk.is_bottom() && self.admits_kind(d, dk)
                });
            }
            A::Cons(_, _, cs) if cs.len() == 1 => match &cs[0] {
                Value::Bound(op, x)
                    if !matches!(op, crate::ir::BoundOp::Match | crate::ir::BoundOp::NotMatch)
                        && !x.scalar_kind().overlaps(Kind::STRING | Kind::BYTES) =>
                {
                    return true;
                }
                c @ Value::Validator(_) if self.constraint_kind(c) != Kind::TOP => return true,
                _ => {}
            },
            _ => {}
        }
        for w in self.witness_candidates(b, b) {
            if w.scalar_kind().overlaps(ks) && self.admits_concrete(b, &w).0 {
                return true;
            }
        }
        if ks.overlaps(Kind::STRUCT) {
            let s = self.empty_composite(false);
            if self.admits_concrete(b, &s).0 {
                return true;
            }
        }
        if ks.overlaps(Kind::LIST) {
            let l = self.empty_composite(true);
            if self.admits_concrete(b, &l).0 {
                return true;
            }
        }
        false
    }

    /// `{}` or `[]` as a value.
    pub(crate) fn empty_composite(&mut self, list: bool) -> Value {
        let v = self.store.new_vertex(crate::label::Label::index(0), None);
        let vx = self.store.vm(v);
        vx.arc_type = ArcType::Member;
        vx.is_disjunct = true;
        vx.is_struct = !list;
        vx.is_list = list;
        vx.kind = if list { Kind::LIST } else { Kind::STRUCT };
        vx.status = Status::Final;
        Value::Vertex(v)
    }

    /// Go's `admitsAny`.
    fn admits_any(&mut self, v: &A) -> bool {
        if let A::Bottom = v {
            return false;
        }
        let k = self.a_kind(v);
        self.admits_kind(v, k)
    }

    /// Go's `inhabited`.
    fn inhabited(&mut self, v: VertexId) -> bool {
        if let Some(&r) = self.memo().inhabited.get(&v) {
            return r;
        }
        self.memo().inhabited.insert(v, true);
        let is_list = self.store.v(v).is_list;
        let mut r = true;
        for a in self.store.v(v).arcs.clone() {
            let ax = self.store.v(a);
            let skip = if is_list {
                ax.label.as_index().is_none()
            } else {
                !ax.label.is_regular() || ax.arc_type > ArcType::Required
            };
            if skip {
                continue;
            }
            self.finalize(a);
            let av = self.unwrap_vertex(a);
            if !self.admits_any(&av) {
                r = false;
                break;
            }
        }
        self.memo().inhabited.insert(v, r);
        r
    }

    /// Go's `refutesComposite`.
    fn refutes_composite(&mut self, a: VertexId, b: VertexId) -> bool {
        if let Some(&r) = self.memo().pairs.get(&(a, b)) {
            return r;
        }
        self.memo().pairs.insert((a, b), false);
        let (la, lb) = (self.store.v(a).is_list, self.store.v(b).is_list);
        let r = match (la, lb) {
            (true, true) => self.refutes_elems(a, b),
            (false, false) => self.refutes_fields(a, b),
            _ => false,
        };
        self.memo().pairs.insert((a, b), r);
        r
    }

    /// Go's `refutesFields`.
    fn refutes_fields(&mut self, a: VertexId, b: VertexId) -> bool {
        let correlated = self.correlated_fields(b);
        for y in self.store.v(b).arcs.clone() {
            let yx = self.store.v(y);
            let label = yx.label;
            if !label.is_regular()
                || yx.arc_type == ArcType::NotPresent
                || correlated.contains(&label)
            {
                continue;
            }
            let Some(x) = self
                .store
                .v(a)
                .arcs
                .iter()
                .copied()
                .find(|&x| self.store.v(x).label == label)
            else {
                continue;
            };
            if self.store.v(x).arc_type == ArcType::NotPresent {
                continue;
            }
            self.finalize(x);
            self.finalize(y);
            let (ax, ay) = (self.unwrap_vertex(x), self.unwrap_vertex(y));
            if self.refutes(&ax, &ay) {
                return true;
            }
        }
        false
    }

    /// Go's `correlatedFields`: the fields of struct `s` that an expression within `s`
    /// refers to, found in the values of its fields, resolved in their own environments, and
    /// in the literals `s` was built from, directly or through the references among its
    /// conjuncts, whose declarations resolve in an environment holding `s`. Nested scopes
    /// resolve in an environment with an empty vertex, so that only references to `s` or
    /// beyond resolve.
    fn correlated_fields(&mut self, s: VertexId) -> FxSet<crate::label::Label> {
        let mut m = FxSet::default();
        let mut seen = FxSet::default();
        seen.insert(s);
        let mut todo = vec![s];
        while let Some(v) = todo.pop() {
            for c in self.store.v(v).conjuncts.clone() {
                let ConjExpr::Expr(e) = c.expr else { continue };
                match self.prog.ir(e).clone() {
                    Ir::Struct(id) => {
                        let env = self.new_env(Some(c.env), s);
                        self.corr_decls(s, env, id, &mut m);
                    }
                    _ if self.is_resolver(e) => {
                        if let Ok(Some(r)) = self.resolve(e, c.env) {
                            let r = self.store.deref(r);
                            if seen.insert(r) {
                                todo.push(r);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for a in self.store.v(s).arcs.clone() {
            for c in self.store.v(a).conjuncts.clone() {
                if let ConjExpr::Expr(e) = c.expr {
                    self.corr_walk(s, c.env, e, &mut m);
                }
            }
        }
        m
    }

    /// Go's `correlatedFields` `decls`.
    fn corr_decls(&mut self, s: VertexId, env: EnvId, sid: StructId, m: &mut FxSet<Label>) {
        // The struct's `let` declarations are among its declarations in Go.
        for (_, id) in self.prog.struct_lets(sid).to_vec() {
            self.corr_walk(s, env, self.prog.let_expr(id), m);
        }
        for d in &self.prog.strukt(sid).decls.clone() {
            match d {
                Decl::Field { value, .. } | Decl::Embed(value) => self.corr_walk(s, env, *value, m),
                Decl::Dynamic { key, value, .. }
                | Decl::Pattern {
                    filter: key, value, ..
                } => {
                    self.corr_walk(s, env, *key, m);
                    self.corr_walk(s, env, *value, m);
                }
                Decl::Ellipsis => {}
                Decl::Comprehension(c) => self.corr_comprehension(s, env, c, m),
            }
        }
    }

    /// Go's `correlatedFields` `comprehension`.
    fn corr_comprehension(
        &mut self,
        s: VertexId,
        mut env: EnvId,
        c: &Comprehension,
        m: &mut FxSet<Label>,
    ) {
        if let Some(fb) = c.fallback {
            self.corr_walk(s, env, fb, m);
        }
        for cl in &c.clauses {
            match cl {
                Clause::For { src, .. } => {
                    self.corr_walk(s, env, *src, m);
                    env = self.empty_scope(env);
                }
                // The correlation walk follows the body without introducing a try binding.
                Clause::Try { .. } => {}
                Clause::Let { expr, .. } => {
                    self.corr_walk(s, env, *expr, m);
                    env = self.empty_scope(env);
                }
                Clause::If(x, _) => self.corr_walk(s, env, *x, m),
            }
        }
        self.corr_walk(s, env, c.body, m);
    }

    /// Go's `correlatedFields` `resolve`: marks the field of `s` that the reference `r`
    /// resolves into, reporting whether it resolved.
    fn corr_resolve(&mut self, s: VertexId, env: EnvId, r: ExprId, m: &mut FxSet<Label>) -> bool {
        let Ok(Some(v)) = self.resolve(r, env) else {
            return false;
        };
        let mut w = Some(v);
        while let Some(x) = w {
            let p = self.store.v(x).parent;
            if p == Some(s) {
                m.insert(self.store.v(x).label);
                break;
            }
            w = p;
        }
        true
    }

    /// Go's `correlatedFields` `walk`.
    fn corr_walk(&mut self, s: VertexId, env: EnvId, x: ExprId, m: &mut FxSet<Label>) {
        match self.prog.ir(x).clone() {
            Ir::Selector { x: y, .. } => {
                if !self.corr_resolve(s, env, x, m) {
                    self.corr_walk(s, env, y, m);
                }
            }
            Ir::Index { x: y, index } => {
                if !self.corr_resolve(s, env, x, m) {
                    self.corr_walk(s, env, y, m);
                    self.corr_walk(s, env, index, m);
                }
            }
            Ir::LetRef { up, id } => {
                // Go resolves the let and walks its declaration among the literal's: the
                // let's expression in its scope.
                let env = self.env_up(env, up);
                self.corr_walk(s, env, self.prog.let_expr(id), m);
            }
            _ if self.is_resolver(x) => {
                self.corr_resolve(s, env, x, m);
            }
            Ir::Slice { x, lo, hi } => {
                for e in [Some(x), lo, hi].into_iter().flatten() {
                    self.corr_walk(s, env, e, m);
                }
            }
            Ir::Bound { x, .. } | Ir::Unary { x, .. } | Ir::Open(x) => self.corr_walk(s, env, x, m),
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) => {
                self.corr_walk(s, env, x, m);
                self.corr_walk(s, env, y, m);
            }
            Ir::Interpolation { exprs, .. } => {
                for e in exprs {
                    self.corr_walk(s, env, e, m);
                }
            }
            Ir::Disjunction { elems, .. } => {
                for (e, _) in elems {
                    self.corr_walk(s, env, e, m);
                }
            }
            Ir::Call { func, args, .. } => {
                self.corr_walk(s, env, func, m);
                for e in args {
                    self.corr_walk(s, env, e, m);
                }
            }
            Ir::Func(f) => {
                for p in &f.params {
                    for e in [p.value, p.default].into_iter().flatten() {
                        self.corr_walk(s, env, e, m);
                    }
                }
                if let Some(r) = f.ret {
                    self.corr_walk(s, env, r, m);
                }
                if let Some(b) = f.body {
                    let inner = self.empty_scope(env);
                    self.corr_walk(s, inner, b, m);
                }
            }
            Ir::Struct(id) => {
                let inner = self.empty_scope(env);
                self.corr_decls(s, inner, id, m);
            }
            Ir::List { elems, rest, .. } => {
                let inner = self.empty_scope(env);
                for el in elems {
                    match el {
                        ListElem::Vertex(_) => {}
                        ListElem::Expr(e) => self.corr_walk(s, inner, e, m),
                        ListElem::Comprehension(c) => self.corr_comprehension(s, inner, &c, m),
                    }
                }
                if let Some(Some(e)) = rest {
                    self.corr_walk(s, inner, e, m);
                }
            }
            _ => {}
        }
    }

    /// Go's `refutesElems`.
    fn refutes_elems(&mut self, a: VertexId, b: VertexId) -> bool {
        let xs = self.list_arcs(a);
        let ys = self.list_arcs(b);
        let mut yv = Vec::with_capacity(ys.len());
        for &y in &ys {
            self.finalize(y);
            let u = self.unwrap_vertex(y);
            if !self.admits_any(&u) {
                return false;
            }
            yv.push(u);
        }
        let mut tb = None;
        if self.store.v(b).list_open {
            let t = self.list_tail(b);
            if self.admits_any(&t) {
                tb = Some(t);
            }
        }
        if tb.is_none() && ys.len() < xs.len() {
            return true;
        }
        if self.store.v(a).list_open {
            let ta = self.list_tail(a);
            for y in &yv[xs.len().min(ys.len())..] {
                if self.refutes(&ta, y) {
                    return true;
                }
            }
            if let Some(tb) = &tb
                && self.refutes(&ta, tb)
            {
                return true;
            }
        } else if ys.len() > xs.len() || tb.is_some() {
            return true;
        }
        for i in 0..xs.len().min(ys.len()) {
            self.finalize(xs[i]);
            let xa = self.unwrap_vertex(xs[i]);
            if self.refutes(&xa, &yv[i]) {
                return true;
            }
        }
        false
    }

    fn list_arcs(&self, v: VertexId) -> Vec<VertexId> {
        let x = self.store.v(v);
        x.arcs
            .iter()
            .copied()
            .filter(|&a| self.store.v(a).label.as_index().is_some())
            .collect()
    }

    /// Go's `ListTail`: what open list `v` requires of further elements.
    fn list_tail(&mut self, v: VertexId) -> A {
        let rest = self
            .store
            .v(v)
            .checks()
            .map_or_else(Vec::new, |e| e.list_rest.clone());
        if rest.is_empty() {
            return A::Top;
        }
        let w = self
            .store
            .new_vertex(crate::label::Label::index(0), Some(v));
        let wx = self.store.vm(w);
        wx.arc_type = ArcType::Member;
        wx.is_disjunct = true;
        for (e, env, close) in rest {
            wx.conjuncts.push(crate::store::Conjunct {
                expr: ConjExpr::Expr(e),
                env,
                close,
            });
        }
        self.finalize(w);
        self.unwrap_vertex(w)
    }

    /// Go's `funcTypeAdmits`: whether function type `a` admits every function value `b`
    /// admits, and whether that is decided.
    fn func_type_admits(&mut self, a: &FuncValue, b: &FuncValue) -> (bool, bool) {
        let (Some(sa), Some(sb)) = (self.plain_func_type(a), self.plain_func_type(b)) else {
            return (false, false);
        };
        let (la, lb) = (self.func_lit(sa), self.func_lit(sb));
        if la.open || lb.open || la.params.len() != lb.params.len() {
            return (false, false);
        }
        if sa == sb {
            return (true, true);
        }
        if self.memo().fn_depth >= MAX_FUNC_TYPE_DEPTH {
            return (false, false);
        }
        let matches = match_params(&la, &lb, true);
        if matches.contains(&None) {
            return (false, false);
        }
        if let Some(&ok) = self.memo().fn_pairs.get(&(sa, sb)) {
            return (ok, true);
        }
        let lits = (sa.lit, sb.lit);
        if self.memo().fn_active.contains(&lits) {
            return (true, true);
        }
        self.memo().fn_active.insert(lits);
        self.memo().fn_depth += 1;
        let ok = self.func_signature_admits(sa, &la, sb, &lb, &matches);
        self.memo().fn_depth -= 1;
        self.memo().fn_active.remove(&lits);
        self.memo().fn_pairs.insert((sa, sb), ok);
        (ok, true)
    }

    /// Go's `funcSignatureAdmits`.
    fn func_signature_admits(
        &mut self,
        sa: FuncType,
        la: &FuncLit,
        sb: FuncType,
        lb: &FuncLit,
        matches: &[Option<usize>],
    ) -> bool {
        for (i, j) in matches.iter().enumerate() {
            let Some(j) = *j else { continue };
            if !self.covers(sb.env, lb.params[j].value, sa.env, la.params[i].value) {
                return false;
            }
        }
        self.covers(sa.env, la.ret, sb.env, lb.ret)
    }

    /// Go's `plainFuncType`.
    fn plain_func_type(&self, v: &FuncValue) -> Option<FuncType> {
        if self.func_lit(v.head).body.is_some() || v.is_partial() {
            return None;
        }
        v.types.iter().all(|t| *t == v.head).then_some(v.head)
    }
}

/// Go's `kindValue`.
pub(crate) fn kind_value(k: Kind) -> A {
    if k == Kind::TOP { A::Top } else { A::Basic(k) }
}
