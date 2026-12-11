//! Equality of values (Go's `Value.Equals`: `adt.Equal` without flags).

use std::collections::HashSet;

use crate::kind::{DefaultMode, Kind};
use crate::runtime::Runtime;
use crate::store::VertexId;
use crate::value::{Value, scalar_eq};

impl Runtime {
    /// Whether `a` and `b` are the same value (Go's `Value.Equals`): defaults are taken,
    /// regular and required fields, definitions and hidden fields compare recursively,
    /// optional fields are ignored, and non-concrete values compare as written (`int`,
    /// `>0`, `strings.MinRunes(3)`, `1 | 2`, in order).
    pub fn equals(&mut self, a: VertexId, b: VertexId) -> bool {
        self.equal_vertex(a, b, &mut HashSet::new())
    }

    /// Go's `equalVertex`. `seen` holds the pairs in progress: a recursive value leading
    /// back to one is equal so far.
    fn equal_vertex(
        &mut self,
        x: VertexId,
        y: VertexId,
        seen: &mut HashSet<(VertexId, VertexId)>,
    ) -> bool {
        if self.eng.store.v(x).arc_type != self.eng.store.v(y).arc_type {
            return false;
        }
        let (x, y) = (self.resolved(x), self.resolved(y));
        if x == y || !seen.insert((x, y)) {
            return true;
        }
        let r = self.equal_resolved(x, y, seen);
        seen.remove(&(x, y));
        r
    }

    fn equal_resolved(
        &mut self,
        x: VertexId,
        y: VertexId,
        seen: &mut HashSet<(VertexId, VertexId)>,
    ) -> bool {
        // `ConcreteDefault`: a disjunction with one default is that default.
        let (x, y) = (self.default_or_self(x), self.default_or_self(y));
        if x == y {
            return true;
        }
        let (kx, ky) = (self.incomplete_kind(x), self.incomplete_kind(y));
        // An int and a float may still be equal; other kinds may not.
        if kx != ky && ((kx | Kind::NUMBER) != Kind::NUMBER || (ky | Kind::NUMBER) != Kind::NUMBER)
        {
            return false;
        }
        let (fx, fy) = (self.fields(x), self.fields(y));
        for a in fx.iter().filter(|f| !f.optional) {
            let Some(b) = fy.iter().find(|b| b.label == a.label) else {
                return false;
            };
            if a.required != b.required || b.optional || !self.equal_vertex(a.value, b.value, seen)
            {
                return false;
            }
        }
        for b in fy.iter().filter(|f| !f.optional) {
            if !fx.iter().any(|a| a.label == b.label && !a.optional) {
                return false;
            }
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

    fn default_or_self(&mut self, v: VertexId) -> VertexId {
        match self.default(v) {
            Some(d) => self.resolved(d),
            None => v,
        }
    }

    /// Go's `equalTerminal` on the base values: disjunctions (alternatives in order, only
    /// the defaults if several are marked), then the value with its bounds and validators
    /// (a `Conjunction`, in order).
    fn equal_terminal(
        &mut self,
        x: VertexId,
        y: VertexId,
        seen: &mut HashSet<(VertexId, VertexId)>,
    ) -> bool {
        let (dx, dy) = (self.alternatives(x), self.alternatives(y));
        if dx.len() != dy.len() {
            return false;
        }
        if !dx.is_empty() {
            return dx
                .iter()
                .zip(&dy)
                .all(|(a, b)| self.equal_value(a, b, seen));
        }
        let (bx, by) = (self.eng.value_of(x), self.eng.value_of(y));
        if !self.equal_value(&bx, &by, seen) {
            return false;
        }
        let cx: Vec<Value> = self
            .eng
            .store
            .v(x)
            .constraints()
            .iter()
            .map(|c| c.0.clone())
            .collect();
        let cy: Vec<Value> = self
            .eng
            .store
            .v(y)
            .constraints()
            .iter()
            .map(|c| c.0.clone())
            .collect();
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

    fn equal_value(
        &mut self,
        a: &Value,
        b: &Value,
        seen: &mut HashSet<(VertexId, VertexId)>,
    ) -> bool {
        match (a, b) {
            (Value::Vertex(x), Value::Vertex(y)) => self.equal_vertex(*x, *y, seen),
            (Value::Top, Value::Top) | (Value::Bottom(_), Value::Bottom(_)) => true,
            (Value::Basic(x), Value::Basic(y)) => x == y,
            (Value::Bound(o, x), Value::Bound(p, y)) => o == p && self.equal_value(x, y, seen),
            (Value::Validator(x), Value::Validator(y)) => {
                x.func == y.func
                    && x.args.len() == y.args.len()
                    && x.args
                        .iter()
                        .zip(&y.args)
                        .all(|(a, b)| self.equal_value(a, b, seen))
            }
            _ => scalar_eq(a, b),
        }
    }
}
