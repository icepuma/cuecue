//! Equality of values (Go's `adt.Equal`: without flags for `Value.Equals`, or with
//! `RegularOnly`).

use std::collections::HashSet;

use crate::ir::{ArcType, BoundOp};
use crate::kind::{DefaultMode, Kind};
use crate::runtime::Runtime;
use crate::store::{Status, VertexId};
use crate::value::{Value, scalar_eq};

/// One comparison: the pairs in progress and Go's `RegularOnly` flag.
#[derive(Default)]
struct Walk {
    pairs: HashSet<(VertexId, VertexId)>,
    regular_only: bool,
    // Go compares the currently available value of an inline schema.
    validator_argument: bool,
}

impl Runtime {
    /// Whether `a` and `b` are the same value (Go's `Value.Equals`): defaults are taken,
    /// regular and required fields, definitions and hidden fields compare recursively,
    /// optional fields are ignored, and non-concrete values compare as written (`int`,
    /// `>0`, `strings.MinRunes(3)`, `1 | 2`, in order).
    pub fn equals(&mut self, a: VertexId, b: VertexId) -> bool {
        !self.is_zero(a) && !self.is_zero(b) && self.equal_vertex(a, b, &mut Walk::default())
    }

    /// [`Runtime::equals`] with Go's `RegularOnly` (`list.UniqueItems`): definitions and
    /// hidden fields are skipped at every level.
    pub fn equals_regular(&mut self, a: VertexId, b: VertexId) -> bool {
        let mut w = Walk {
            regular_only: true,
            ..Walk::default()
        };
        self.equal_vertex(a, b, &mut w)
    }

    /// Go's `equalVertex`. `seen` holds the pairs in progress: a recursive value leading
    /// back to one is equal so far.
    fn equal_vertex(&mut self, x: VertexId, y: VertexId, seen: &mut Walk) -> bool {
        if self.eng.store.v(x).arc_type != self.eng.store.v(y).arc_type {
            return false;
        }
        // A raw validator can have a known field set before its inline
        // arguments have a base value. Reading those arcs must not evaluate
        // their children. Named fields are ordinary package values.
        let pending = |id| {
            let v = self.eng.store.v(self.eng.store.deref(id));
            seen.validator_argument && v.in_temp && v.status == Status::Unprocessed
        };
        let (x, y, pending) = match (pending(x), pending(y)) {
            (true, true) => (self.eng.store.deref(x), self.eng.store.deref(y), true),
            (false, false) => (self.resolved(x), self.resolved(y), false),
            _ => return false,
        };
        if x == y || !seen.pairs.insert((x, y)) {
            return true;
        }
        let r = crate::grow_stack(|| {
            if pending {
                self.equal_arcs(x, y, seen)
            } else {
                self.equal_resolved(x, y, seen)
            }
        });
        seen.pairs.remove(&(x, y));
        r
    }

    fn equal_resolved(&mut self, x: VertexId, y: VertexId, seen: &mut Walk) -> bool {
        // `ConcreteDefault`: a disjunction with one default is that default.
        let (x, y) = (self.default_or_self(x), self.default_or_self(y));
        if x == y {
            return true;
        }
        // A tie compares only the marked alternatives. Their individual
        // comparisons check kinds without including any rejected arms.
        let (dx, dy) = (self.alternatives(x), self.alternatives(y));
        if dx.len() != dy.len() {
            return false;
        }
        if dx.is_empty() {
            // Compare the current base values without forcing validator arguments.
            let (kx, ky) = (self.vertex_kind(x), self.vertex_kind(y));
            // An int and a float may still be equal; other kinds may not.
            if kx != ky
                && ((kx | Kind::NUMBER) != Kind::NUMBER || (ky | Kind::NUMBER) != Kind::NUMBER)
            {
                return false;
            }
        }
        if !self.equal_arcs(x, y, seen) {
            return false;
        }
        if !dx.is_empty() {
            return dx
                .iter()
                .zip(&dy)
                .all(|(a, b)| self.equal_value(a, b, seen));
        }
        let composite = |rt: &Self, v: VertexId| {
            let s = rt.eng.store.v(v);
            s.is_struct || s.is_list
        };
        match (composite(self, x), composite(self, y)) {
            (true, true) => true,
            (false, false) => self.equal_terminal(x, y, seen),
            _ => false,
        }
    }

    /// Compare only the arcs already present. The recursive comparison
    /// checks the arc type before following either reference.
    fn equal_arcs(&mut self, x: VertexId, y: VertexId, seen: &mut Walk) -> bool {
        let visible = |id| {
            self.eng
                .store
                .v(id)
                .arcs
                .iter()
                .filter_map(|&child| {
                    let arc = self.eng.store.v(child);
                    (arc.arc_type <= ArcType::Required
                        && (!seen.regular_only || arc.label.is_data()))
                    .then_some((arc.label, child))
                })
                .collect::<Vec<_>>()
        };
        let (left, right) = (visible(x), visible(y));
        left.len() == right.len()
            && left.into_iter().all(|(label, a)| {
                right
                    .iter()
                    .find(|(other, _)| *other == label)
                    .is_some_and(|&(_, b)| self.equal_vertex(a, b, seen))
            })
    }

    fn default_or_self(&mut self, v: VertexId) -> VertexId {
        match self.default(v) {
            Some(d) => self.resolved(d),
            None => v,
        }
    }

    /// Compare the base value and its ordered bounds and validators.
    fn equal_terminal(&mut self, x: VertexId, y: VertexId, seen: &mut Walk) -> bool {
        let (bx, by) = (self.eng.value_of(x), self.eng.value_of(y));
        if !self.equal_value(&bx, &by, seen) {
            return false;
        }
        // In Go's `getValidators` order: the lower bound, the upper bound, then the checks.
        let order = |c: &Value| match c {
            Value::Bound(BoundOp::Gt | BoundOp::Ge, ..) => 0,
            Value::Bound(BoundOp::Lt | BoundOp::Le, ..) => 1,
            _ => 2,
        };
        let mut cx: Vec<Value> = self
            .eng
            .store
            .v(x)
            .constraints()
            .iter()
            .map(|c| c.0.clone())
            .collect();
        let mut cy: Vec<Value> = self
            .eng
            .store
            .v(y)
            .constraints()
            .iter()
            .map(|c| c.0.clone())
            .collect();
        cx.sort_by_key(order);
        cy.sort_by_key(order);
        cx.len() == cy.len()
            && cx
                .iter()
                .zip(&cy)
                .all(|(a, b)| self.equal_value(a, b, seen))
    }

    /// The alternatives of a disjunction vertex (Go's `Disjunction.Default` for several
    /// defaults), or none.
    fn alternatives(&self, v: VertexId) -> Vec<Value> {
        let s = self.eng.store.v(v);
        if !s.is_disjunction {
            return Vec::new();
        }
        let ds = s.disjuncts();
        let marked = ds.iter().any(|d| d.mode == DefaultMode::Is);
        ds.iter()
            .filter(|d| !marked || d.mode == DefaultMode::Is)
            .map(|d| d.value.clone())
            .collect()
    }

    fn equal_value(&mut self, a: &Value, b: &Value, seen: &mut Walk) -> bool {
        crate::grow_stack(|| match (a, b) {
            (Value::Vertex(x), Value::Vertex(y)) => self.equal_vertex(*x, *y, seen),
            (Value::Top, Value::Top) | (Value::Bottom(_), Value::Bottom(_)) => true,
            (Value::Basic(x), Value::Basic(y)) => x == y,
            (Value::Bound(o, x, ..), Value::Bound(p, y, ..)) => {
                o == p && self.equal_value(x, y, seen)
            }
            (Value::Validator(x), Value::Validator(y)) => {
                let outer = std::mem::replace(&mut seen.validator_argument, true);
                let equal = x.func == y.func
                    && x.args.len() == y.args.len()
                    && x.args
                        .iter()
                        .zip(&y.args)
                        .all(|(a, b)| self.equal_value(a, b, seen));
                seen.validator_argument = outer;
                equal
            }
            _ => scalar_eq(a, b),
        })
    }
}
