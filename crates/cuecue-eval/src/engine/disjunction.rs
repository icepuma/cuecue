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
use crate::ir::{ArcType, Pos};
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
                self.empty_disjunction(v, &errs);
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
    fn empty_disjunction(&mut self, v: VertexId, errs: &[Arc<Bottom>]) {
        let b = self.disjunct_error(v, errs);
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
            // An error keeps the path of the field it is in (Go's `errNode`).
            if e.path.is_some() {
                return Some(e.clone());
            }
            let mut e = (**e).clone();
            e.path = Some(self.path_of(v));
            return Some(e.arc());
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

    /// The error of a disjunction none of whose disjuncts survived (Go's `collectErrors` and
    /// `disjunctError`): user errors (`_|_`) take precedence, the others then only lend
    /// their positions; a single remaining error is reported as is.
    fn disjunct_error(&self, v: VertexId, errs: &[Arc<Bottom>]) -> Arc<Bottom> {
        let (user, others): (Vec<_>, Vec<_>) =
            errs.iter().cloned().partition(|e| e.code == ErrCode::User);
        let code = others.iter().map(|e| e.code).fold(ErrCode::Eval, |a, b| {
            if go_rank(b) > go_rank(a) { b } else { a }
        });
        let mut disjuncts = self.select_errors(v, &others);
        let mut pos = Vec::new();
        if !user.is_empty() {
            pos = std::mem::replace(&mut disjuncts, self.select_errors(v, &user));
        }
        if disjuncts.is_empty() {
            return Bottom::new(code, "empty disjunction").arc();
        }
        let disjuncts = self.sanitize(v, disjuncts);
        let extra = pos.first().map_or_default(|e| input_positions(e));
        if let [only] = disjuncts.as_slice() {
            let mut b = (**only).clone();
            b.code = code;
            return b.at_all(&extra).arc();
        }
        let mut b = Bottom::new(
            code,
            format!("{} errors in empty disjunction:", disjuncts.len()),
        )
        .at_all(&extra);
        b.children = disjuncts;
        b.sorted_children = true;
        b.arc()
    }

    /// The errors of failed disjuncts worth reporting (Go's `selectErrors`): all of a few;
    /// of more, only those adding a position or, at a shared position, a message.
    fn select_errors(&self, v: VertexId, a: &[Arc<Bottom>]) -> Vec<Arc<Bottom>> {
        let mut errs: Vec<Arc<Bottom>> = Vec::new();
        let append = |errs: &mut Vec<Arc<Bottom>>, b: &Arc<Bottom>| {
            for e in flatten(b) {
                if !errs.iter().any(|x| Arc::ptr_eq(x, &e)) {
                    errs.push(e);
                }
            }
        };
        if a.len() <= 2 {
            for b in a {
                append(&mut errs, b);
            }
            return errs;
        }
        // Go keeps the errors from the first incomplete one on, if there is one.
        let first = a
            .iter()
            .position(|b| go_rank(b.code) >= go_rank(ErrCode::Incomplete))
            .unwrap_or(0);
        let mut seen: Vec<(Option<Pos>, String)> = Vec::new();
        for b in &a[first..] {
            let list = flatten(b);
            let msg = if list.len() == 1 {
                self.render(v, &list[0])
            } else {
                String::new()
            };
            let mut add = |p: Option<Pos>| {
                if (p.is_none() || seen.iter().any(|(q, _)| *q == p))
                    && (msg.is_empty() || seen.iter().any(|(q, m)| *q == p && *m == msg))
                {
                    return false;
                }
                seen.push((p, msg.clone()));
                append(&mut errs, b);
                true
            };
            if add(position(&list[0])) {
                continue;
            }
            for p in input_positions(&list[0]) {
                if add(Some(p)) {
                    break;
                }
            }
        }
        errs
    }

    /// Drops errors with the position, path and message of an earlier one (Go's
    /// `errors.Sanitize`; ordering is left to the reporting).
    fn sanitize(&self, v: VertexId, errs: Vec<Arc<Bottom>>) -> Vec<Arc<Bottom>> {
        let mut out = Vec::new();
        let mut keys: Vec<(Option<Pos>, String)> = Vec::new();
        for e in errs {
            let k = (position(&e), self.render(v, &e));
            if !keys.contains(&k) {
                keys.push(k);
                out.push(e);
            }
        }
        out
    }

    /// An error as Go's `Error()` renders it: `path: message`, the path being that of the
    /// disjunction unless the error has its own.
    fn render(&self, v: VertexId, e: &Bottom) -> String {
        let path = match &e.path {
            Some(p) => self.path_string(p),
            None => self.path_string(&self.path_of(v)),
        };
        if path.is_empty() {
            e.msg.clone()
        } else {
            format!("{path}: {}", e.msg)
        }
    }
}

/// Go's order of error codes (`adt.ErrorCode`): a failed disjunction takes the highest code
/// of its disjuncts.
fn go_rank(c: ErrCode) -> u8 {
    match c {
        ErrCode::Eval => 0,
        ErrCode::User => 1,
        ErrCode::StructuralCycle => 2,
        ErrCode::Incomplete => 3,
        ErrCode::Cycle => 4,
    }
}

/// The errors an error stands for: itself, then those it lists (Go's `errors.Errors`).
fn flatten(b: &Arc<Bottom>) -> Vec<Arc<Bottom>> {
    if b.children.is_empty() {
        return vec![b.clone()];
    }
    let mut head = (**b).clone();
    head.children = Vec::new();
    let mut out = vec![head.arc()];
    for c in &b.children {
        out.extend(flatten(c));
    }
    out
}

/// Go's `Position()`: the primary position, if any.
fn position(b: &Bottom) -> Option<Pos> {
    if b.primary {
        b.pos.first().copied()
    } else {
        None
    }
}

/// Go's `InputPositions()`: the positions other than the primary one.
fn input_positions(b: &Bottom) -> Vec<Pos> {
    b.pos[usize::from(b.primary && !b.pos.is_empty())..].to_vec()
}
