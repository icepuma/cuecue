//! Disjunctions: evaluating each disjunct in its own vertex, eliminating failures, defaults.
//!
//! The first disjunction found in a vertex `v` is expanded here: for each term, a disjunct vertex
//! is created with all of `v`'s conjuncts plus the choice of that term. Further disjunctions are
//! handled recursively inside the disjunct vertices, which then are disjunctions themselves; their
//! results are flattened, combining default modes (spec rules M and U).

use std::sync::Arc;

use crate::engine::Engine;
use crate::engine::unify::NodeCtx;
use crate::error::{Bottom, ErrCode};
use crate::ir::ArcType;
use crate::kind::DefaultMode;
use crate::store::{Disjunct, Status, VertexId};
use crate::value::Value;

impl Engine {
    pub(crate) fn process_disjunctions(&mut self, ctx: &mut NodeCtx) {
        let v = ctx.v;
        let d = ctx.disjunctions[0].clone();
        let base: Vec<_> = self
            .store
            .v(v)
            .extra
            .as_ref()
            .map_or_default(|e| e.choices.clone());
        // Survivors with the mode of their term here and of the nested disjunctions.
        let mut raw: Vec<(Value, DefaultMode, DefaultMode)> = Vec::new();
        let mut errs: Vec<Arc<Bottom>> = Vec::new();
        // First skip the terms the discriminator quick-check rejects; if none survives,
        // evaluate them all, for the same errors.
        let mut quick = true;
        // Go evaluates the disjunctions of one vertex as a cross product, and those nested in
        // a chosen term within that disjunct. Here both are expanded inside the disjunct; tell
        // them apart so that defaults are dropped only for nested ones.
        let sibling = !base.is_empty() && self.disj_siblings.contains(&d.key);
        let mark = self.disj_siblings.len();
        self.disj_siblings
            .extend(ctx.disjunctions[1..].iter().map(|x| x.key));
        loop {
            raw.clear();
            errs.clear();
            let mut rejected = false;
            let mut known = Vec::new();
            for (i, (term, marked)) in d.terms.iter().enumerate() {
                if quick && self.term_conflicts(v, term, &mut known) {
                    rejected = true;
                    continue;
                }
                let mode = DefaultMode::of_term(d.has_defaults, *marked);
                let dv = self.store.new_vertex(self.store.v(v).label, Some(v));
                let conjuncts = self.store.v(v).conjuncts.clone();
                let at = self.store.v(v).arc_type;
                {
                    let x = self.store.vm(dv);
                    x.is_disjunct = true;
                    x.arc_type = at;
                    x.conjuncts = conjuncts;
                    let mut choices = base.clone();
                    choices.push((d.key, u32::try_from(i).unwrap_or(u32::MAX)));
                    x.extra().choices = choices;
                }
                self.enter_disjunct(v, dv);
                self.finalize(dv);
                self.leave_disjunct(v);
                let dv = self.store.deref(dv);
                if let Some(e) = self.hard_error(dv) {
                    errs.push(e);
                    continue;
                }
                if self.store.v(dv).is_disjunction {
                    for sub in self.store.v(dv).disjuncts().to_vec() {
                        raw.push((sub.value, mode, sub.mode));
                    }
                } else {
                    raw.push((Value::Vertex(dv), mode, DefaultMode::Maybe));
                }
            }
            if raw.is_empty() && rejected && quick {
                quick = false;
                continue;
            }
            break;
        }
        self.disj_siblings.truncate(mark);
        // A disjunction nested in a chosen term whose defaults were all eliminated has no
        // defaults (Go's `crossProduct`: `_ | *((_ | *"x") & "y")` is `*"y" | _`).
        // With sibling disjunctions (`r: string | *null, r: string | *"x"`), Go's cross
        // product drops the defaults of a side none of whose defaults survives (`*null`).
        // ponytail: pairs this disjunction with the product of the later ones (A × (B × C)),
        // not Go's left fold ((A × B) × C).
        let pair = ctx.disjunctions.len() > 1;
        let none_is = |k: usize| {
            !raw.iter()
                .any(|r| (if k == 1 { r.1 } else { r.2 }) == DefaultMode::Is)
        };
        let drop = (!base.is_empty() && !sibling || pair) && none_is(1);
        let drop_sub = pair && none_is(2);
        let mut results: Vec<Disjunct> = Vec::with_capacity(raw.len());
        let mut non_maybe = false;
        for (value, outer, sub) in raw {
            let outer = if drop { DefaultMode::Maybe } else { outer };
            let sub = if drop_sub { DefaultMode::Maybe } else { sub };
            let mode = outer.unify(sub);
            non_maybe |= mode != DefaultMode::Maybe;
            self.push_disjunct(&mut results, value, mode);
        }
        if non_maybe {
            for r in &mut results {
                if r.mode == DefaultMode::Maybe {
                    r.mode = DefaultMode::Not;
                }
            }
        }
        match results.len() {
            0 => {
                let b = if errs.len() == 1 {
                    errs.pop()
                        .unwrap_or_else(|| Bottom::eval("empty disjunction").arc())
                } else {
                    let code = errs.iter().map(|e| e.code).max().unwrap_or(ErrCode::Eval);
                    let mut b =
                        Bottom::new(code, format!("{} errors in empty disjunction:", errs.len()));
                    b.children = errs;
                    b.arc()
                };
                self.add_err(v, b);
            }
            // Inside an outer disjunct, a sole survivor still carries its default mode
            // (`(*1 | 2) & (1 | *2)`): keep it a disjunction for the outer one to flatten.
            1 if !base.is_empty() && results[0].mode != DefaultMode::Maybe => {
                let vx = self.store.vm(v);
                vx.is_disjunction = true;
                vx.extra().disjuncts = results;
            }
            1 => {
                let r = results.pop().map(|d| d.value);
                match r {
                    Some(Value::Vertex(x)) => {
                        let vx = self.store.vm(v);
                        vx.forward = Some(x);
                    }
                    Some(other) => self.meet(v, other, crate::ir::Pos::NONE),
                    None => {}
                }
            }
            _ => {
                let vx = self.store.vm(v);
                vx.is_disjunction = true;
                vx.extra().disjuncts = results;
            }
        }
    }

    /// Discriminator quick-check: whether the term evidently fails against `v`, because a
    /// field it declares with a literal value contradicts the concrete value `v` already has
    /// for that field (`{t!: "r1"}` against `t: "leaf"`). `v` only gets more specific in the
    /// disjunct, so the disjunct would fail on that field. `known` caches `v`'s field values.
    fn term_conflicts(
        &mut self,
        v: VertexId,
        term: &crate::store::Conjunct,
        known: &mut Vec<(crate::label::Label, Option<Value>)>,
    ) -> bool {
        let crate::store::ConjExpr::Expr(e) = term.expr else {
            return false;
        };
        let crate::ir::Ir::Struct(sid) = *self.prog.ir(e) else {
            return false;
        };
        let decls = self.prog.strukt(sid).decls.clone();
        for decl in decls {
            let crate::ir::Decl::Field { label, arc, value } = decl else {
                continue;
            };
            if !Self::literal_shape(self.prog.ir(value)) {
                continue;
            }
            let val = if let Some((_, x)) = known.iter().find(|(l, _)| *l == label) {
                x.clone()
            } else {
                let x = self.base_field(v, label, arc);
                known.push((label, x.clone()));
                x
            };
            if let Some(val) = val
                && self.lit_conflicts(value, &val)
            {
                return true;
            }
        }
        false
    }

    /// The value of `v`'s field `label`, if `v` has it and it or the term's field is a member.
    fn base_field(
        &mut self,
        v: VertexId,
        label: crate::label::Label,
        term_arc: crate::ir::ArcType,
    ) -> Option<Value> {
        let a = self.store.arc(v, label)?;
        let at = self.store.v(a).arc_type;
        if at != crate::ir::ArcType::Member && term_arc != crate::ir::ArcType::Member {
            return None;
        }
        if at == crate::ir::ArcType::NotPresent {
            return None;
        }
        // Evaluated in a scratch vertex: the arc itself may already be marked as not allowed
        // by `v`'s closedness, which the disjunct may change.
        let conjuncts = self.store.v(a).conjuncts.clone();
        let t = self.store.new_vertex(label, Some(v));
        let tx = self.store.vm(t);
        tx.arc_type = crate::ir::ArcType::Member;
        tx.is_disjunct = true;
        tx.conjuncts = conjuncts;
        Some(self.value_of(t))
    }

    /// Literal expressions [`Self::lit_conflicts`] understands.
    fn literal_shape(ir: &crate::ir::Ir) -> bool {
        use crate::ir::Ir;
        matches!(
            ir,
            Ir::Str(_) | Ir::Bool(_) | Ir::Null | Ir::List { .. } | Ir::Disjunction { .. }
        )
    }

    /// Whether literal expression `e` evidently does not unify with the concrete value `val`.
    fn lit_conflicts(&mut self, e: crate::ir::ExprId, val: &Value) -> bool {
        use crate::ir::{Ir, ListElem};
        let vertex = match val {
            Value::Vertex(w) => Some(self.store.deref(*w)),
            _ => None,
        };
        // A disjunction may still become any of its values; an error or a non-concrete scalar
        // proves nothing.
        if vertex.is_some_and(|w| {
            let x = self.store.v(w);
            x.is_disjunction || x.err.is_some()
        }) {
            return false;
        }
        let is_list = vertex.is_some_and(|w| self.store.v(w).is_list);
        let is_struct = vertex.is_some_and(|w| self.store.v(w).is_struct);
        let concrete = val.is_concrete_scalar() || is_list || is_struct;
        match self.prog.ir(e).clone() {
            Ir::Str(s) => concrete && !matches!(val, Value::Str(t) if *t == s),
            Ir::Bool(b) => concrete && !matches!(val, Value::Bool(c) if *c == b),
            Ir::Null => concrete && !matches!(val, Value::Null),
            Ir::Disjunction { elems, .. } => elems
                .iter()
                .all(|&(x, _)| Self::literal_shape(self.prog.ir(x)) && self.lit_conflicts(x, val)),
            Ir::List { elems, .. } => {
                if !is_list {
                    return val.is_concrete_scalar() || is_struct;
                }
                let Some(w) = vertex else { return false };
                for (i, el) in elems.iter().enumerate() {
                    let ListElem::Expr(x) = *el else { return false };
                    if !Self::literal_shape(self.prog.ir(x)) {
                        continue;
                    }
                    let label = crate::label::Label::index(u32::try_from(i).unwrap_or(u32::MAX));
                    let Some(a) = self.store.arc(w, label) else {
                        continue;
                    };
                    let ev = self.value_of(a);
                    if self.lit_conflicts(x, &ev) {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn push_disjunct(&mut self, out: &mut Vec<Disjunct>, value: Value, mode: DefaultMode) {
        for d in out.iter_mut() {
            if self.same_value(&d.value, &value) {
                if mode == DefaultMode::Is {
                    d.mode = DefaultMode::Is;
                }
                return;
            }
        }
        out.push(Disjunct { value, mode });
    }

    /// Equality of evaluated values, including non-concrete ones (for deduplication).
    fn same_value(&mut self, a: &Value, b: &Value) -> bool {
        // `[]` and `[...T]` export alike but are different values.
        if let (Value::Vertex(x), Value::Vertex(y)) = (a, b) {
            let (x, y) = (self.store.deref(*x), self.store.deref(*y));
            let (xs, ys) = (self.store.v(x), self.store.v(y));
            if xs.is_list && ys.is_list && xs.list_open != ys.list_open {
                return false;
            }
            // Structural equality also compares optional, required, hidden and definition
            // fields (`{a: 1, b?: int} | {a: 1}` keeps both).
            if x != y && !self.same_other_arcs(x, y) {
                return false;
            }
        }
        let ca = self.is_concrete_deep(a);
        let cb = self.is_concrete_deep(b);
        if ca && cb {
            return self.values_equal(a, b);
        }
        if ca != cb {
            return false;
        }
        let (Value::Vertex(x), Value::Vertex(y)) = (a, b) else {
            return self.fmt_value(a) == self.fmt_value(b);
        };
        let (x, y) = (self.store.deref(*x), self.store.deref(*y));
        if x == y {
            return true;
        }
        let (xs, ys) = (self.store.v(x).clone(), self.store.v(y).clone());
        if xs.is_struct != ys.is_struct || xs.is_list != ys.is_list || xs.kind != ys.kind {
            return false;
        }
        if xs.allowed().len() != ys.allowed().len() {
            return false;
        }
        let fx = self.data_arcs(x);
        let fy = self.data_arcs(y);
        if fx.len() != fy.len() {
            return false;
        }
        if fx.is_empty() {
            return self.fmt_value(a) == self.fmt_value(b);
        }
        for ((l1, a1), (l2, a2)) in fx.into_iter().zip(fy) {
            if l1 != l2 {
                return false;
            }
            let (v1, v2) = (self.value_of(a1), self.value_of(a2));
            if !self.same_value(&v1, &v2) {
                return false;
            }
        }
        true
    }

    /// Whether the fields of `x` and `y` other than regular members have the same labels,
    /// arc types and values.
    fn same_other_arcs(&mut self, x: VertexId, y: VertexId) -> bool {
        let fx = self.other_arcs(x);
        let fy = self.other_arcs(y);
        if fx.len() != fy.len() {
            return false;
        }
        for (l, at, a) in fx {
            let Some(&(_, bt, b)) = fy.iter().find(|(m, _, _)| *m == l) else {
                return false;
            };
            if at != bt {
                return false;
            }
            let (va, vb) = (Value::Vertex(a), Value::Vertex(b));
            if self.fmt_value(&va) != self.fmt_value(&vb) {
                return false;
            }
        }
        true
    }

    fn other_arcs(&self, v: VertexId) -> Vec<(crate::label::Label, ArcType, VertexId)> {
        self.store
            .v(v)
            .arcs
            .iter()
            .filter_map(|&a| {
                let ax = self.store.v(a);
                let data = ax.label.is_data() && ax.arc_type == ArcType::Member;
                (!data && ax.arc_type != ArcType::NotPresent).then_some((ax.label, ax.arc_type, a))
            })
            .collect()
    }

    /// The first error other than a reference cycle in `v` or its member and required
    /// fields, recursively: it eliminates a disjunct (Go's `getErrorAll`). An incomplete
    /// error counts, since a disjunct is evaluated to the end (`{b: y + 1} | {c: 1}`).
    pub(crate) fn hard_error(&mut self, v: VertexId) -> Option<Arc<Bottom>> {
        let v = self.store.deref(v);
        let x = self.store.v(v);
        if let Some(e) = &x.err
            && e.code != ErrCode::Cycle
        {
            return Some(e.clone());
        }
        if x.status != Status::Final && x.status != Status::Finalizing {
            return None;
        }
        let arcs = x.arcs.clone();
        for a in arcs {
            if self.store.v(a).arc_type > ArcType::Required {
                continue;
            }
            if let Some(e) = self.hard_error(a) {
                return Some(e);
            }
        }
        None
    }
}
