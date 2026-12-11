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
        let mut results: Vec<Disjunct> = Vec::new();
        let mut errs: Vec<Arc<Bottom>> = Vec::new();
        for (i, (_, marked)) in d.terms.iter().enumerate() {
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
            self.finalize(dv);
            let dv = self.store.deref(dv);
            if let Some(e) = self.hard_error(dv) {
                errs.push(e);
                continue;
            }
            if self.store.v(dv).is_disjunction {
                for sub in self.store.v(dv).disjuncts().to_vec() {
                    self.push_disjunct(&mut results, sub.value, mode.unify(sub.mode));
                }
            } else {
                self.push_disjunct(&mut results, Value::Vertex(dv), mode);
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

    /// The first non-incomplete error in `v` or its regular fields, recursively.
    pub(crate) fn hard_error(&mut self, v: VertexId) -> Option<Arc<Bottom>> {
        let v = self.store.deref(v);
        let x = self.store.v(v);
        if let Some(e) = &x.err
            && !e.is_incomplete()
        {
            return Some(e.clone());
        }
        if x.status != Status::Final && x.status != Status::Finalizing {
            return None;
        }
        let arcs = x.arcs.clone();
        for a in arcs {
            if self.store.v(a).arc_type != crate::ir::ArcType::Member {
                continue;
            }
            if let Some(e) = self.hard_error(a) {
                return Some(e);
            }
        }
        None
    }
}
