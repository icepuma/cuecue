//! Subsumption (Go's `Value.Subsume`) and recursive closedness.

use std::cmp::Ordering;

use crate::inspect::{Constraint, Literal};
use crate::kind::Kind;
use crate::runtime::Runtime;
use crate::store::VertexId;

/// How deep [`Runtime::subsumes`] descends into structs and lists (recursive schemas stop
/// here and are assumed to agree).
const MAX_DEPTH: u32 = 32;

fn same(a: &Literal, b: &Literal) -> bool {
    match (a, b) {
        (Literal::Null, Literal::Null) => true,
        (Literal::Bool(x), Literal::Bool(y)) => x == y,
        (Literal::Num(x), Literal::Num(y)) => x.compare(y) == Ordering::Equal,
        (Literal::String(x), Literal::String(y)) => x == y,
        (Literal::Bytes(x), Literal::Bytes(y)) => x == y,
        _ => false,
    }
}

/// Whether bound `b` (of the subsumed value) implies bound `a`.
fn implies(b: &Constraint, a: &Constraint) -> bool {
    let (Constraint::Bound { op: ao, value: av }, Constraint::Bound { op: bo, value: bv }) = (a, b)
    else {
        return match (a, b) {
            (
                Constraint::Validator { name: an, args: aa },
                Constraint::Validator { name: bn, args: ba },
            ) => an == bn && aa.len() == ba.len() && aa.iter().zip(ba).all(|(x, y)| same(x, y)),
            _ => false,
        };
    };
    if ao == bo && same(av, bv) {
        return true;
    }
    let (Literal::Num(x), Literal::Num(y)) = (av, bv) else {
        return false;
    };
    let c = y.compare(x);
    match (*ao, *bo) {
        (">=", ">=" | ">") | (">", ">") => c != Ordering::Less,
        (">", ">=") => c == Ordering::Greater,
        ("<=", "<=" | "<") | ("<", "<") => c != Ordering::Greater,
        ("<", "<=") => c == Ordering::Less,
        _ => false,
    }
}

impl Runtime {
    /// Whether every instance of `b` is an instance of `a` (Go's `a.Subsume(b)`), defaults
    /// ignored. Structs compare field by field, a closed `a` rejects fields it does not
    /// declare; bounds compare numerically (`>=0` subsumes `>1`).
    pub fn subsumes(&mut self, a: VertexId, b: VertexId) -> bool {
        self.subsumes_at(a, b, 0, false)
    }

    /// [`Runtime::subsumes`] in schema mode (Go's `a.Subsume(b, cue.Schema())`): closedness
    /// and optionality are ignored, so `{}` subsumes `{x: string}` even in a definition.
    pub fn subsumes_schema(&mut self, a: VertexId, b: VertexId) -> bool {
        self.subsumes_at(a, b, 0, true)
    }

    fn subsumes_at(&mut self, a: VertexId, b: VertexId, depth: u32, schema: bool) -> bool {
        if depth > MAX_DEPTH || a == b {
            return true;
        }
        if let Some(d) = self.disjunction(b) {
            return d
                .values
                .into_iter()
                .all(|x| self.subsumes_at(a, x, depth + 1, schema));
        }
        if let Some(d) = self.disjunction(a) {
            return d
                .values
                .into_iter()
                .any(|x| self.subsumes_at(x, b, depth + 1, schema));
        }
        let (ka, kb) = (self.incomplete_kind(a), self.incomplete_kind(b));
        if kb == Kind::BOTTOM {
            return true;
        }
        if (kb | ka) != ka {
            return false;
        }
        let (la, lb) = (self.literal(a), self.literal(b));
        if let Some(la) = la {
            return lb.is_some_and(|lb| same(&la, &lb));
        }
        if lb.is_some() {
            let u = self.unify(&[a, b]);
            return self.validate(u, false).is_empty();
        }
        let cb = self.constraints(b);
        if !self
            .constraints(a)
            .iter()
            .all(|c| cb.iter().any(|d| implies(d, c)))
        {
            return false;
        }
        if ka == Kind::STRUCT && kb == Kind::STRUCT {
            return self.struct_subsumes(a, b, depth, schema);
        }
        if ka == Kind::LIST && kb == Kind::LIST {
            let (ea, eb) = (self.fields(a), self.fields(b));
            let (oa, ob) = (self.list_info(a), self.list_info(b));
            if !schema && oa == Some(false) && (ob != Some(false) || ea.len() != eb.len()) {
                return false;
            }
            if ea.len() > eb.len() {
                return false;
            }
            return ea
                .iter()
                .zip(&eb)
                .all(|(x, y)| self.subsumes_at(x.value, y.value, depth + 1, schema));
        }
        true
    }

    fn struct_subsumes(&mut self, a: VertexId, b: VertexId, depth: u32, schema: bool) -> bool {
        let fa = self.fields(a);
        let fb = self.fields(b);
        for f in &fa {
            let g = fb.iter().find(|g| g.label == f.label);
            match g {
                None if schema || f.optional || f.is_definition() || f.is_hidden() => {}
                None => return false,
                Some(g) => {
                    if !schema
                        && ((g.optional && !f.optional)
                            || (g.required && !f.required && !f.optional))
                    {
                        return false;
                    }
                    if !self.subsumes_at(f.value, g.value, depth + 1, schema) {
                        return false;
                    }
                }
            }
        }
        schema
            || !(self.is_closed(a)
                && self.patterns(a).is_empty()
                && fb.iter().any(|g| {
                    g.label.is_regular() && !g.optional && !fa.iter().any(|f| f.label == g.label)
                }))
    }

    /// Whether struct `v` and everything below it is closed, as for a value reached through
    /// a definition (Go's `IsClosedRecursively`): `v` itself is closed by a definition, not
    /// only by `close()`.
    pub fn is_closed_recursively(&mut self, v: VertexId) -> bool {
        if !self.is_closed(v) {
            return false;
        }
        // A definition closes recursively; `close()` and `#{}` only the outer struct. The
        // value is reached through a definition if a definition label is on its path or it
        // is declared by a reference to one.
        let mut cur = Some(v);
        while let Some(x) = cur {
            if self.eng.store.v(x).label.is_def() {
                return true;
            }
            cur = self.eng.store.v(x).parent;
        }
        self.reference(v).is_some_and(|r| {
            r.path
                .iter()
                .any(|s| s.starts_with('#') || s.starts_with("_#"))
        })
    }
}

impl Runtime {
    /// The kind of `v` if it is concrete (Go's `Value.Kind`), default applied: a struct or
    /// list literal counts, a value with only validators or bounds is `BOTTOM`.
    pub fn kind(&mut self, v: VertexId) -> Kind {
        if let Some(l) = self.literal(v) {
            return match l {
                Literal::Null => Kind::NULL,
                Literal::Bool(_) => Kind::BOOL,
                Literal::Num(n) if n.is_int() => Kind::INT,
                Literal::Num(_) => Kind::FLOAT,
                Literal::String(_) => Kind::STRING,
                Literal::Bytes(_) => Kind::BYTES,
            };
        }
        let w = self.resolved(v);
        let w = if self.eng.store.v(w).is_disjunction {
            match self.eng.default_vertex(w) {
                Some(d) => self.resolved(d),
                None => return Kind::BOTTOM,
            }
        } else {
            w
        };
        let x = self.eng.store.v(w);
        if x.err.as_ref().is_some_and(|e| !e.is_incomplete()) {
            Kind::BOTTOM
        } else if x.is_list {
            Kind::LIST
        } else if x.is_struct {
            Kind::STRUCT
        } else {
            Kind::BOTTOM
        }
    }
}
