//! Disjunctions: evaluating each disjunct in its own vertex, eliminating failures, defaults.
//!
//! The disjunctions found in a vertex `v` fold left into a cross product, as in Go's
//! `processDisjunctions`: a disjunct vertex holds all of `v`'s conjuncts with the terms chosen
//! so far, the later disjunctions deferred. Disjunctions nested in a chosen term are expanded
//! inside the disjunct vertex, which then is a disjunction itself, and are unrolled.

use std::sync::Arc;

use crate::engine::Engine;
use crate::engine::unify::NodeCtx;
use crate::error::{Bottom, ErrCode};
use crate::ir::ArcType;
use crate::kind::DefaultMode;
use crate::store::{DisjKey, Disjunct, Status, VertexId};
use crate::value::Value;

/// A result of the cross product so far (Go's disjunct `nodeContext`): the terms chosen,
/// the default mode (`defaultMode`) and that of the last term (`origDefaultMode`).
struct Partial {
    choices: Vec<(DisjKey, u32)>,
    mode: DefaultMode,
    orig: DefaultMode,
    value: Value,
}

/// Go's `combineDefault2`.
fn combine_default2(a: DefaultMode, b: DefaultMode, drop_a: bool, drop_b: bool) -> DefaultMode {
    let a = if drop_a { DefaultMode::Maybe } else { a };
    let b = if drop_b { DefaultMode::Maybe } else { b };
    a.unify(b)
}

impl Engine {
    /// Go's `processDisjunctions`: the disjunctions of `v` fold left into a cross product.
    /// Each step evaluates every partial result with each term of the next disjunction (the
    /// later disjunctions deferred), drops failures and duplicates, and combines default
    /// modes as Go's `crossProduct` does. Disjunctions nested in a chosen term are expanded
    /// inside its disjunct vertex and unrolled here.
    pub(crate) fn process_disjunctions(&mut self, ctx: &mut NodeCtx) {
        let v = ctx.v;
        let disjs = ctx.disjunctions.clone();
        let ex = self.store.v(v).extra.as_ref();
        let base: Vec<_> = ex.map_or_default(|e| e.choices.clone());
        let left = ex.map_or(DefaultMode::Maybe, |e| e.left_mode);
        let mut cross = vec![Partial {
            choices: base.clone(),
            mode: left,
            orig: DefaultMode::Maybe,
            value: Value::Vertex(v),
        }];
        for (k, d) in disjs.iter().enumerate() {
            let last = k + 1 == disjs.len();
            let deferred: Vec<DisjKey> = disjs[k + 1..].iter().map(|x| x.key).collect();
            let mut errs: Vec<Arc<Bottom>> = Vec::new();
            let mut tmp: Vec<(Partial, VertexId)> = Vec::new();
            let (mut left_drops, mut right_drops) = (true, true);
            for p in &cross {
                for (j, (_, marked)) in d.terms.iter().enumerate() {
                    let m = DefaultMode::of_term(d.has_defaults, *marked);
                    let mut choices = p.choices.clone();
                    choices.push((d.key, u32::try_from(j).unwrap_or(u32::MAX)));
                    let dv = self.disjunct_vertex(v, choices.clone(), &deferred, p.mode);
                    // Until the last step a disjunct misses the deferred disjunctions: like
                    // Go's `attemptOnly`, it is only expanded, and only its own errors that no
                    // further conjunct can resolve eliminate it.
                    self.enter_disjunct(v, dv);
                    if last {
                        self.finalize(dv);
                    } else {
                        self.expand(dv);
                    }
                    self.leave_disjunct(v);
                    let dv = self.store.deref(dv);
                    let err = if last {
                        self.hard_error(dv)
                    } else {
                        self.store
                            .v(dv)
                            .err
                            .clone()
                            .filter(|e| !e.is_incomplete() && e.code != ErrCode::Cycle)
                    };
                    if let Some(e) = err {
                        errs.push(e);
                        continue;
                    }
                    if p.mode == DefaultMode::Is || p.orig == DefaultMode::Is {
                        left_drops = false;
                    }
                    if m == DefaultMode::Is {
                        right_drops = false;
                    }
                    let r = Partial {
                        choices,
                        mode: p.mode,
                        orig: m,
                        value: Value::Vertex(dv),
                    };
                    tmp.push((r, dv));
                }
            }
            let mut dst: Vec<Partial> = Vec::with_capacity(tmp.len());
            let mut non_maybe = false;
            for (r, dv) in tmp {
                if self.store.v(dv).is_disjunction {
                    // Unroll the disjunctions nested in the chosen term.
                    for x in self.store.v(dv).disjuncts().to_vec() {
                        let m = r.orig.unify(x.mode);
                        let mode = combine_default2(r.mode, m, left_drops, false);
                        non_maybe |= mode != DefaultMode::Maybe;
                        let choices = match &x.value {
                            Value::Vertex(w) => self
                                .store
                                .v(self.store.deref(*w))
                                .extra
                                .as_ref()
                                .map_or_else(|| r.choices.clone(), |e| e.choices.clone()),
                            _ => r.choices.clone(),
                        };
                        let x = Partial {
                            choices,
                            mode,
                            orig: r.orig,
                            value: x.value,
                        };
                        self.append_disjunct(&mut dst, x);
                    }
                } else {
                    let mode = combine_default2(r.mode, r.orig, left_drops, right_drops);
                    self.append_disjunct(&mut dst, Partial { mode, ..r });
                }
            }
            if non_maybe {
                for r in &mut dst {
                    if r.mode == DefaultMode::Maybe {
                        r.mode = DefaultMode::Not;
                    }
                }
            }
            if dst.is_empty() {
                self.empty_disjunction(v, errs);
                return;
            }
            cross = dst;
        }
        let mut results: Vec<Disjunct> = cross
            .into_iter()
            .map(|p| Disjunct {
                value: p.value,
                mode: p.mode,
            })
            .collect();
        match results.len() {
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

    /// A disjunct vertex of `v`: `v`'s conjuncts with the terms in `choices` chosen, the
    /// `deferred` disjunctions left out, and `left` as the default mode so far.
    fn disjunct_vertex(
        &mut self,
        v: VertexId,
        choices: Vec<(DisjKey, u32)>,
        deferred: &[DisjKey],
        left: DefaultMode,
    ) -> VertexId {
        let dv = self.store.new_vertex(self.store.v(v).label, Some(v));
        let conjuncts = self.store.v(v).conjuncts.clone();
        let at = self.store.v(v).arc_type;
        let x = self.store.vm(dv);
        x.is_disjunct = true;
        x.arc_type = at;
        x.conjuncts = conjuncts;
        let ex = x.extra();
        ex.choices = choices;
        ex.deferred = deferred.to_vec();
        ex.left_mode = left;
        dv
    }

    /// Go's `appendDisjunct`: adds `x` unless an equal result is there, whose default mode
    /// then becomes `Is` if `x`'s is.
    fn append_disjunct(&mut self, out: &mut Vec<Partial>, x: Partial) {
        for d in out.iter_mut() {
            if self.comparable(&d.value)
                && self.comparable(&x.value)
                && self.same_value(&d.value, &x.value)
            {
                if x.mode == DefaultMode::Is {
                    d.mode = DefaultMode::Is;
                }
                return;
            }
        }
        out.push(x);
    }

    /// Whether `x` can be compared with another result: it is no partial disjunct whose
    /// fields are not evaluated yet (Go compares those with `equalPartialNode`; here they are
    /// kept apart, and the last step deduplicates them).
    fn comparable(&self, x: &Value) -> bool {
        let Value::Vertex(w) = x else { return true };
        let w = self.store.deref(*w);
        let wx = self.store.v(w);
        wx.status >= Status::Finalizing
            || wx
                .arcs
                .iter()
                .all(|&a| self.store.v(a).status == Status::Final)
    }

    /// All terms of a disjunction failed.
    fn empty_disjunction(&mut self, v: VertexId, mut errs: Vec<Arc<Bottom>>) {
        // Go's `errors.Sanitize` (`disjunctError`): errors sharing a position, path and
        // message count once.
        let mut seen = Vec::new();
        errs.retain(|e| {
            let k = (e.position(), e.path.clone(), e.msg.clone());
            let new = !seen.contains(&k);
            if new {
                seen.push(k);
            }
            new
        });
        let b = if errs.len() == 1 {
            errs.pop()
                .unwrap_or_else(|| Bottom::eval("empty disjunction").arc())
        } else {
            let code = errs.iter().map(|e| e.code).max().unwrap_or(ErrCode::Eval);
            let mut b = Bottom::new(code, format!("{} errors in empty disjunction:", errs.len()));
            b.children = errs;
            b.sorted_children = true;
            b.arc()
        };
        self.add_err(v, b);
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
