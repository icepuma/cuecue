//! Structure sharing (Go's `share.go`) and typed sharing (rawkode/cue `typed_share.go`).
//!
//! A vertex whose conjuncts are all plain references becomes an alias (`forward`) of the vertex
//! `w` the first one denotes, instead of copying and re-evaluating `w`'s conjuncts, when that
//! gives the same value:
//!
//! - **plain**: the reference is the only conjunct;
//! - **typed**: every other conjunct is a reference to a vertex `w` already unified closed
//!   (`a0 & #T` where `a0` is already a `#T`): unification is idempotent and `w`'s closedness is
//!   at least as strict.
//!
//! A typed reference may also be a disjunction of definitions without defaults, one of which
//! `w` unified while it evidently conflicts with the others (`n0 & #Node`, `#Node: #Task |
//! #Group`).
//!
//! This turns reference chains and fan-ins (billion laughs, `deps: [a0, b0]` graphs) from
//! exponential into linear. Sharing is refused where it could change the result (Go's
//! `shareIfPossible` guards): a closedness context on the reference, a target that is not part
//! of the tree (inline values, `let`, disjuncts being evaluated), a target among the vertex's
//! ancestors or descendants or already followed above it (structural cycles).
//!
//! Only *deeply finished* targets are shared (`Vertex::deep`): a finished target cannot contain
//! the sharing vertex or its ancestors, so shared structure stays acyclic and every walk over
//! it terminates. An unfinished target is finished first, but only while no vertex is half
//! expanded (it could read one as incomplete and keep that error) and outside disjuncts being
//! evaluated (a discarded disjunct must not leave a target evaluated in its context);
//! otherwise the conjuncts are copied as before. A shared vertex keeps its target's field order,
//! as in Go, except where Go evaluates a typed reference anew and sorts (`Vertex::sorted`).

use crate::engine::Engine;
use crate::ir::{ArcType, Ir};
use crate::label::Label;
use crate::store::{ConjExpr, Status, VertexId};
use crate::value::Value;

impl Engine {
    /// The vertex `v` can share instead of evaluating its conjuncts, and whether that is a
    /// typed share.
    pub(crate) fn share_target(&mut self, v: VertexId) -> Option<(VertexId, bool)> {
        if self.sharing.contains(&v) {
            return None;
        }
        self.sharing.push(v);
        // Looked up while its references resolve, `v` is in progress, as when its conjuncts
        // are evaluated: a cycle through it is incomplete, not an error.
        self.store.vm(v).status = Status::Expanding;
        let w = self.share_target_inner(v);
        let vx = self.store.vm(v);
        if vx.status == Status::Expanding {
            vx.status = Status::Unprocessed;
        }
        self.sharing.pop();
        w
    }

    fn share_target_inner(&mut self, v: VertexId) -> Option<(VertexId, bool)> {
        let x = self.store.v(v);
        // Disjuncts carry choices; temporaries for inline values hold their expression.
        if x.conjuncts.is_empty()
            || x.err.is_some()
            || x.extra
                .as_ref()
                .is_some_and(|e| !e.choices.is_empty() || e.temp_of.is_some())
        {
            return None;
        }
        let mut refs = Vec::with_capacity(x.conjuncts.len());
        for c in &x.conjuncts {
            let ConjExpr::Expr(e) = c.expr else {
                return None;
            };
            if !matches!(
                self.prog.ir(e),
                Ir::FieldRef { .. } | Ir::Selector { .. } | Ir::Index { .. } | Ir::Import(_)
            ) {
                return None;
            }
            refs.push((e, c.env, c.close.group.is_none() && !c.close.open));
        }
        // The shared reference must be neither closed nor opened by its context; the others
        // are absorbed (opened, one only loses closedness `w` already has).
        let (e, env, _) = *refs.iter().find(|r| r.2)?;
        let w = self.resolve(e, env).ok()??;
        let w = self.store.deref(w);
        if w == v {
            return None;
        }
        let st = self.store.v(w).status;
        if matches!(st, Status::Expanding | Status::Finalizing)
            || self.is_ancestor(w, v)
            || self.is_ancestor(v, w)
            || !self.rooted(w)
            || !self.member_path(v)
            || self.followed_above(v, w)
        {
            return None;
        }
        if st != Status::Final {
            // Evaluating `w` now is safe only when nothing is half-expanded: it could see
            // such a vertex incomplete and keep the error (`q: {m: p, if m.v == 1 {..}}`,
            // `p: {a: q.x}`).
            if self.expanding > 0 || self.in_open_disjunct(v) {
                return None;
            }
            // Looked up while the target is evaluated, `v` is evaluated as usual (it has no
            // fields yet to be looked up in).
            self.store.vm(v).status = Status::Unprocessed;
            self.finalize(w);
            if self.store.v(v).status != Status::Unprocessed {
                // Evaluated meanwhile, through a reference cycle.
                return None;
            }
            self.store.vm(v).status = Status::Expanding;
        }
        let w = self.store.deref(w);
        // `w` and everything below it finished: it cannot contain `v` or its ancestors
        // (members still being evaluated), so shared structure stays acyclic.
        if !self.store.v(w).deep
            || w == v
            || self.is_ancestor(w, v)
            || !self.rooted(w)
            || self.followed_above(v, w)
        {
            return None;
        }
        if refs.len() > 1 {
            for &(e2, env2, _) in &refs {
                if e2 == e && env2 == env {
                    continue;
                }
                let d = self.resolve(e2, env2).ok()??;
                let d = self.store.deref(d);
                if d != w && !self.typed_by(w, d, 0) {
                    return None;
                }
            }
        }
        // Typed by several references (`d: [s.foo]` in a `#A2` with `d: [...#Any]` where `s:
        // [string]: #Any`), or as below: Go evaluates the vertex anew, the definitions batch
        // with the copied literals, form a cycle and the fields sort by name.
        let sorted = refs.len() > 2 || (refs.len() > 1 && self.typed_in_batch(w));
        Some((w, sorted))
    }

    /// Whether `w` is a disjunct typed only by a disjunction unified with a literal (`ts:
    /// [string]: (#T | #U) & {id: nm}`), not by its field directly. Go evaluates a typed
    /// reference to it anew, the literal and the definition then batch as explicit, form a
    /// cycle and the fields sort by name (see `Vertex::sorted`).
    fn typed_in_batch(&self, w: VertexId) -> bool {
        let mut arc = w;
        while self.store.v(arc).is_disjunct {
            match self.store.v(arc).parent {
                Some(p) => arc = p,
                None => return false,
            }
        }
        if arc == w
            || self
                .store
                .v(arc)
                .extra
                .as_ref()
                .is_some_and(|x| !x.typed.is_empty())
        {
            return false;
        }
        self.store.v(arc).conjuncts.iter().any(|c| match c.expr {
            ConjExpr::Expr(e) => self.unifies_disjunction(e, 0),
            ConjExpr::Value(_) => false,
        })
    }

    /// Whether `e`, or a term of the disjunction `e` is, is a `&` with a disjunction operand.
    fn unifies_disjunction(&self, e: crate::ir::ExprId, depth: u32) -> bool {
        match self.prog.ir(e) {
            Ir::Unify(a, b) => [*a, *b]
                .iter()
                .any(|&x| matches!(self.prog.ir(x), Ir::Disjunction { .. })),
            Ir::Disjunction { elems, .. } if depth < 4 => elems
                .iter()
                .any(|&(t, _)| self.unifies_disjunction(t, depth + 1)),
            _ => false,
        }
    }

    /// Makes a shared vertex stand for itself again, so an error can be recorded on it (the
    /// vertex it shares is not wrong).
    pub(crate) fn unshare(&mut self, v: VertexId) {
        let vx = self.store.vm(v);
        if vx.shared {
            vx.shared = false;
            vx.sorted = false;
            vx.forward = None;
        }
    }

    /// Whether `w & d` is `w`: `w` unified `d` closed, or `d` is a disjunction of references
    /// without defaults with one such term while `w` evidently conflicts with all the others.
    fn typed_by(&mut self, w: VertexId, d: VertexId, depth: u32) -> bool {
        let followed = |eng: &Self, d: VertexId| {
            eng.store
                .v(w)
                .extra
                .as_ref()
                .is_some_and(|x| x.typed.iter().any(|&t| t == d || eng.store.deref(t) == d))
        };
        if followed(self, d) {
            return true;
        }
        if depth > 4 {
            return false;
        }
        self.expand(d);
        let dx = self.store.v(d);
        if !dx.is_disjunction || dx.conjuncts.len() != 1 {
            return false;
        }
        let c = dx.conjuncts[0].clone();
        let ConjExpr::Expr(e) = c.expr else {
            return false;
        };
        let Ir::Disjunction {
            elems,
            has_defaults: false,
        } = self.prog.ir(e).clone()
        else {
            return false;
        };
        if c.close.open {
            return false;
        }
        let mut matched = false;
        for (t, _) in elems {
            if !matches!(self.prog.ir(t), Ir::FieldRef { .. } | Ir::Selector { .. }) {
                return false;
            }
            let Ok(Some(t)) = self.resolve(t, c.env) else {
                return false;
            };
            let t = self.store.deref(t);
            if !matched && self.typed_by(w, t, depth + 1) {
                matched = true;
            } else if !self.conflicts(w, t) {
                return false;
            }
        }
        matched
    }

    /// Whether `w & t` is evidently bottom: disjoint kinds, a regular field one of them does
    /// not allow, or a field of `t` with a concrete value that `w`'s field contradicts.
    fn conflicts(&mut self, w: VertexId, t: VertexId) -> bool {
        self.expand(t);
        let t = self.store.deref(t);
        let tx = self.store.v(t);
        if tx.err.as_ref().is_some_and(|e| !e.is_incomplete()) {
            return true;
        }
        if tx.is_disjunction || tx.status == Status::Expanding {
            return false;
        }
        let (kw, kt) = (
            self.kind_of(&Value::Vertex(w)),
            self.kind_of(&Value::Vertex(t)),
        );
        if !kw.overlaps(kt) {
            return true;
        }
        let regular = |eng: &Self, v: VertexId| -> Vec<(Label, VertexId)> {
            eng.store
                .v(v)
                .arcs
                .iter()
                .map(|&a| (eng.store.v(a).label, a))
                .filter(|&(l, a)| l.is_regular() && eng.store.v(a).arc_type == ArcType::Member)
                .collect()
        };
        for (l, _) in regular(self, w) {
            if !self.allows(t, l) {
                return true;
            }
        }
        for (l, a) in regular(self, t) {
            if !self.allows(w, l) {
                return true;
            }
            let Some(b) = self.store.arc(w, l) else {
                continue;
            };
            let s = match self.value_of(a) {
                s if s.is_concrete_scalar() => s,
                _ => continue,
            };
            match self.value_of(b) {
                Value::Bottom(e) if !e.is_incomplete() => return true,
                Value::Vertex(x) if !self.store.v(self.store.deref(x)).is_disjunction => {
                    return true;
                }
                o if o.is_concrete_scalar() && !self.values_equal(&o, &s) => return true,
                _ => {}
            }
        }
        false
    }

    /// Whether `v` and its ancestors are all regular members: they are finished in order, so
    /// none of them is finished before `v`.
    fn member_path(&self, v: VertexId) -> bool {
        let mut c = Some(v);
        while let Some(x) = c {
            let vx = self.store.v(x);
            if vx.arc_type != ArcType::Member {
                return false;
            }
            c = vx.parent;
        }
        true
    }

    /// Whether `v` is (inside) a disjunct still being evaluated, which may yet be discarded.
    fn in_open_disjunct(&self, v: VertexId) -> bool {
        let mut c = v;
        while let Some(p) = self.store.v(c).parent {
            let x = self.store.v(c);
            if x.extra.as_ref().is_some_and(|e| !e.choices.is_empty())
                && self.store.deref(p) != self.store.deref(c)
            {
                return true;
            }
            c = p;
        }
        false
    }

    /// Whether `w` is a node of a package's value tree: not a temporary, `let` or a disjunct
    /// that is not (yet) the value of its field.
    fn rooted(&self, w: VertexId) -> bool {
        let mut c = w;
        loop {
            let x = self.store.v(c);
            match x.parent {
                None => return self.pkgs.iter().any(|p| p.root == Some(c)),
                Some(p) => {
                    if x.is_disjunct && self.store.deref(p) != self.store.deref(c) {
                        return false;
                    }
                    c = p;
                }
            }
        }
    }
}
