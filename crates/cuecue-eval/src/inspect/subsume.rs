//! Subsumption (Go's `Value.Subsume`) and recursive closedness.

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::inspect::{Constraint, Literal};
use crate::kind::Kind;
use crate::label::Label;
use crate::runtime::Runtime;
use crate::store::{ConjExpr, Conjunct, VertexId};

/// The state of one subsumption check (Go's `subsumer`).
struct Sub {
    /// Closedness is ignored (Go's `IgnoreClosedness`, `cue.Schema()`).
    schema: bool,
    /// The result may be a false negative (Go's `inexact`): pattern constraints could not
    /// be compared.
    inexact: bool,
    /// The pairs of (resolved) vertices being compared. Recursive values (`#T: {a?: #T}`)
    /// lead back to a pair in progress, which then holds (Go's `active` pairs).
    active: HashSet<(VertexId, VertexId)>,
    /// Both sides take their defaults (Go's `Defaults` and `LeftDefault`, set by trim).
    defaults: bool,
}

impl Sub {
    fn new(schema: bool) -> Self {
        Sub {
            schema,
            inexact: false,
            active: HashSet::new(),
            defaults: false,
        }
    }
}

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
        self.subsumes_at(a, b, &mut Sub::new(false))
    }

    /// [`Runtime::subsumes`] in schema mode (Go's `a.Subsume(b, cue.Schema())`): closedness
    /// is ignored, so `{}` subsumes `{x: string}` even in a definition.
    pub fn subsumes_schema(&mut self, a: VertexId, b: VertexId) -> bool {
        self.subsumes_at(a, b, &mut Sub::new(true))
    }

    /// [`Runtime::subsumes_schema`], also true when the check failed inexactly: pattern
    /// constraints could not be compared, so `a` may subsume `b` after all (Go's error
    /// wrapping `subsume.ErrInexact`, which Go's openapi encoder counts as subsumed).
    pub fn subsumes_schema_inexact(&mut self, a: VertexId, b: VertexId) -> bool {
        let mut s = Sub::new(true);
        self.subsumes_at(a, b, &mut s) || s.inexact
    }

    /// [`Runtime::subsumes`] with defaults taken on both sides (Go's
    /// `subsume.Profile{Defaults: true, LeftDefault: true}`, as `cue trim` uses): `*1 | 2`
    /// subsumes `1`, and `1` subsumes `*1 | 2`.
    pub(crate) fn subsumes_defaults(&mut self, a: VertexId, b: VertexId) -> bool {
        let mut s = Sub::new(false);
        s.defaults = true;
        self.subsumes_at(a, b, &mut s)
    }

    /// The defaults of a disjunction `v` (Go's `Disjunction.Default`), if it has any.
    fn default_disjuncts(&mut self, v: VertexId) -> Option<Vec<VertexId>> {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        if !x.is_disjunction {
            return None;
        }
        let ds: Vec<_> = x
            .disjuncts()
            .iter()
            .filter(|d| d.mode == crate::kind::DefaultMode::Is)
            .map(|d| d.value.clone())
            .collect();
        if ds.is_empty() {
            return None;
        }
        Some(ds.into_iter().map(|d| self.eng.value_vertex(d)).collect())
    }

    fn subsumes_at(&mut self, a: VertexId, b: VertexId, s: &mut Sub) -> bool {
        let key = (self.resolved(a), self.resolved(b));
        if a == b || key.0 == key.1 || !s.active.insert(key) {
            return true;
        }
        let r = self.subsumes_pair(a, b, s);
        s.active.remove(&key);
        r
    }

    fn subsumes_pair(&mut self, a: VertexId, b: VertexId, s: &mut Sub) -> bool {
        // The evaluated disjunctions, not the written ones: a disjunct of `a | *b` still
        // carries that expression, but its value is one alternative.
        if s.defaults {
            // Go: `b` takes its default, `a` its default (a disjunction of several).
            if let Some(d) = self.default_disjuncts(b) {
                return d.into_iter().all(|x| self.subsumes_at(a, x, s));
            }
            if let Some(d) = self.default_disjuncts(a) {
                return d.into_iter().any(|x| self.subsumes_at(x, b, s));
            }
        }
        if let Some(d) = self.disjuncts(b) {
            return d.into_iter().all(|x| self.subsumes_at(a, x, s));
        }
        if let Some(d) = self.disjuncts(a) {
            return d.into_iter().any(|x| self.subsumes_at(x, b, s));
        }
        // Go: an error is subsumed, unless it is incomplete (the value is not final).
        let wb = self.resolved(b);
        if let Some(e) = &self.eng.store.v(wb).err {
            return !e.is_incomplete();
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
            return self.struct_subsumes(a, b, s);
        }
        if ka == Kind::LIST && kb == Kind::LIST {
            let (ea, eb) = (self.fields(a), self.fields(b));
            let (oa, ob) = (self.list_info(a), self.list_info(b));
            if !s.schema && oa == Some(false) && (ob != Some(false) || ea.len() != eb.len()) {
                return false;
            }
            if ea.len() > eb.len() {
                return false;
            }
            return ea
                .iter()
                .zip(&eb)
                .all(|(x, y)| self.subsumes_at(x.value, y.value, s));
        }
        true
    }

    /// The alternatives of `v` if it evaluated to an unresolved disjunction.
    fn disjuncts(&mut self, v: VertexId) -> Option<Vec<VertexId>> {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        if !x.is_disjunction {
            return None;
        }
        let ds: Vec<_> = x.disjuncts().iter().map(|d| d.value.clone()).collect();
        Some(ds.into_iter().map(|d| self.eng.value_vertex(d)).collect())
    }

    /// The value pattern constraints of `v` give a field `label` it does not declare (Go's
    /// `MatchAndInsert`), if any match.
    fn pattern_value(&mut self, v: VertexId, label: Label) -> Option<VertexId> {
        let w = self.resolved(v);
        let ps = self.eng.store.v(w).patterns().to_vec();
        let mut conj = Vec::new();
        for (i, p) in ps.iter().enumerate() {
            if self.eng.pattern_matches(w, i, label) {
                conj.push(Conjunct {
                    expr: ConjExpr::Expr(p.value),
                    env: p.env,
                    close: p.close,
                });
            }
        }
        self.child_of(w, conj)
    }

    /// Go's `subsumer.vertices` for two structs `x` and `y`.
    fn struct_subsumes(&mut self, x: VertexId, y: VertexId, s: &mut Sub) -> bool {
        // Go: `y` counts as closed with defaults taken (`Defaults`, set for
        // `Value.Subsume`), so only a closed `x` against open `y` in `final` mode would
        // fail here, which these checks do not use.
        let x_closed = !s.schema && self.is_closed(x);
        let (fx, fy) = (self.fields(x), self.fields(y));
        let rank = |f: &crate::inspect::FieldInfo| match (f.required, f.optional) {
            (_, true) => 2,
            (true, _) => 1,
            _ => 0,
        };
        for a in &fx {
            let constraint = a.optional || a.required;
            if constraint && self.incomplete_kind(a.value) == Kind::TOP {
                continue;
            }
            let b = match fy.iter().find(|b| b.label == a.label) {
                Some(b) => {
                    if rank(a) < rank(b) {
                        return false;
                    }
                    b.value
                }
                None => {
                    if !constraint {
                        // A regular field of `x` that `y` does not have.
                        return false;
                    }
                    // Go: a field `y` does not accept is bottom there, so subsumed
                    // (`Vertex.Accept`: a closed struct accepts only what its patterns
                    // match, an open one anything).
                    let closed = self.closed_struct(y);
                    match self.pattern_value(y, a.label) {
                        Some(b) => b,
                        None if closed => continue,
                        // No value: `y` allows any, which `x`'s field does not.
                        None => return false,
                    }
                }
            };
            if !self.subsumes_at(a.value, b, s) {
                return false;
            }
        }
        for b in &fy {
            if fx.iter().any(|a| a.label == b.label) {
                continue;
            }
            let wx = self.resolved(x);
            if !self.eng.allows(wx, b.label) {
                if s.schema {
                    continue;
                }
                return false;
            }
            if let Some(a) = self.pattern_value(x, b.label)
                && !self.subsumes_at(a, b.value, s)
            {
                return false;
            }
        }
        self.patterns_subsume(x, y, x_closed, s)
    }

    /// Go's `subsumer.patterns`: the pattern constraints of `x` against those of `y`.
    fn patterns_subsume(&mut self, x: VertexId, y: VertexId, x_closed: bool, s: &mut Sub) -> bool {
        let (px, py) = (self.patterns(x), self.patterns(y));
        if py.is_empty() {
            // Any field `x`'s patterns allow is bottom in a closed `y`.
            return px.is_empty() || self.is_closed(y);
        }
        if px.len() > py.len() || (px.len() < py.len() && x_closed) {
            s.inexact = true;
            return false;
        }
        'outer: for (pf, pv) in px {
            for &(qf, qv) in &py {
                if self.equals(pf, qf) {
                    if !self.subsumes_at(pv, qv, s) {
                        return false;
                    }
                    continue 'outer;
                }
            }
            s.inexact = true;
            return false;
        }
        true
    }

    /// Whether struct `v` is closed for fields it does not have (Go's `!IsOpenStruct()`):
    /// by `close()` or a definition, also an enclosing one (Go's `ClosedRecursive`, which a
    /// vertex takes from its parent, as one evaluated in place of another does), unless it
    /// has `...`.
    fn closed_struct(&mut self, v: VertexId) -> bool {
        if self.is_closed(v) {
            return true;
        }
        let w = self.resolved(v);
        self.closed_recursive(w) && !self.is_explicitly_open(w)
    }

    /// Go's `Vertex.ClosedRecursive`: `v` is a definition, is closed by one (a closedness
    /// group closing recursively), or its parent is closed recursively.
    fn closed_recursive(&self, v: VertexId) -> bool {
        let mut cur = Some(v);
        while let Some(x) = cur {
            let vx = self.eng.store.v(x);
            if vx.label.is_def()
                || vx.allowed().iter().any(|a| {
                    self.eng.groups.closing(a.group)
                        == crate::engine::closedness::Closing::Recursively
                })
            {
                return true;
            }
            cur = vx.parent;
        }
        false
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
