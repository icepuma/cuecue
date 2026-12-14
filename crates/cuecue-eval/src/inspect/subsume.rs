//! Subsumption (Go's `Value.Subsume`) and recursive closedness.

mod function;

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::inspect::{Constraint, Literal};
use crate::kind::Kind;
use crate::runtime::Runtime;
use crate::store::VertexId;
use crate::{Bottom, ExportError, Label};

/// Options for Go CUE's `Value.Subsume`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubsumeOptions {
    /// Compare all alternatives of the right operand, including non-default ones.
    pub raw: bool,
    /// Ignore struct closedness. List lengths still apply.
    pub schema: bool,
    /// Interpret the right operand as final data. This also takes its defaults.
    pub final_data: bool,
}

impl SubsumeOptions {
    fn defaults(self) -> bool {
        !self.raw || self.final_data
    }
}

#[derive(Default)]
struct Sub {
    options: SubsumeOptions,
    // Simplification and trimming can also select defaults on the left.
    left_default: bool,
    inexact: bool,
    active: HashSet<(VertexId, VertexId)>,
    failures: Option<Vec<Failure>>,
}

enum Failure {
    List(VertexId),
    Absent(Label),
    Field(Label, VertexId),
    Extra(Label),
}

impl Sub {
    fn fail(&mut self, reason: Failure) -> bool {
        if let Some(errors) = &mut self.failures {
            errors.push(reason);
        }
        false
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
    let c = match (av, bv) {
        (Literal::Num(x), Literal::Num(y)) => y.compare(x),
        (Literal::String(x), Literal::String(y)) => y.cmp(x),
        (Literal::Bytes(x), Literal::Bytes(y)) => y.cmp(x),
        _ => return false,
    };
    match (*ao, *bo) {
        (">=", ">=" | ">") | (">" | "!=", ">") => c != Ordering::Less,
        (">" | "!=", ">=") => c == Ordering::Greater,
        ("<=", "<=" | "<") | ("<" | "!=", "<") => c != Ordering::Greater,
        ("<" | "!=", "<=") => c == Ordering::Less,
        _ => false,
    }
}

impl Runtime {
    /// Whether `a` subsumes `b`, applying defaults to `b`.
    pub fn subsumes(&mut self, a: VertexId, b: VertexId) -> bool {
        self.subsumes_with(a, b, SubsumeOptions::default())
    }

    /// Check subsumption with the specified Go CUE options.
    pub fn subsumes_with(&mut self, a: VertexId, b: VertexId, options: SubsumeOptions) -> bool {
        self.compare_values(
            a,
            b,
            &mut Sub {
                options,
                ..Sub::default()
            },
        )
    }

    fn compare_values(&mut self, a: VertexId, b: VertexId, s: &mut Sub) -> bool {
        // Go compares completed vertices. A conflict on a regular child
        // makes the containing value bottom, even if the child is absent
        // from the other operand.
        self.eng.finalize(b);
        if let Some((_, err)) = self.eng.fault(b) {
            return !err.is_incomplete();
        }
        self.eng.finalize(a);
        self.eng.fault(a).is_none() && self.subsumes_at(a, b, s)
    }

    /// Compare with diagnostics, preserving the order in which Go appends
    /// errors. A later successful disjunct discards earlier failures.
    pub fn subsume(
        &mut self,
        a: VertexId,
        b: VertexId,
        options: SubsumeOptions,
    ) -> (Vec<ExportError>, bool) {
        let mut s = Sub {
            options,
            failures: Some(Vec::new()),
            ..Sub::default()
        };
        if self.compare_values(a, b, &mut s) {
            return (Vec::new(), false);
        }
        let mut errors = Vec::new();
        let mut report = |err: Bottom| {
            errors.push(ExportError {
                path: vec![],
                err: err.arc(),
                made: true,
            });
        };
        let mut missing = None;
        for failure in s.failures.into_iter().flatten() {
            let err = match failure {
                Failure::Absent(f) => Bottom::eval(format!(
                    "regular field is constraint in subsumed value: {}",
                    self.label_selector(f)
                )),
                Failure::Extra(f) => Bottom::eval(format!(
                    "field not allowed in closed struct: {}",
                    self.label_selector(f)
                )),
                Failure::Field(f, y) => {
                    let label = self.label_selector(f);
                    let value = self.eng.fmt_value(&crate::value::Value::Vertex(y));
                    let err = Bottom::eval(format!("field {label} not present in {value}"))
                        .at_all(&self.eng.node_positions(y));
                    missing = Some(label);
                    err
                }
                Failure::List(y) => {
                    let kind = self.incomplete_kind(y).name();
                    let value = self.eng.fmt_value(&crate::value::Value::Vertex(y));
                    Bottom::eval(format!("list does not subsume {value} (type {kind})"))
                        .at_all(&self.eng.node_positions(y))
                }
            };
            report(err);
        }
        // Go's getError evaluates a fresh vertex. evalStateCI returns this
        // vertex as a value without finalizing its conjuncts.
        let msg = missing.map_or_else(
            || "value not an instance".to_owned(),
            |field| format!("missing field {}", crate::label::quote(&field)),
        );
        report(Bottom::eval(msg));
        (errors, s.inexact)
    }

    /// Ignore struct closedness as in Go's `cue.Schema()`.
    pub fn subsumes_schema(&mut self, a: VertexId, b: VertexId) -> bool {
        self.subsumes_with(
            a,
            b,
            SubsumeOptions {
                schema: true,
                ..SubsumeOptions::default()
            },
        )
    }

    /// Go's `OpenAPI` encoder treats an inexact pattern comparison as success.
    pub fn subsumes_schema_inexact(&mut self, a: VertexId, b: VertexId) -> bool {
        let mut s = Sub::default();
        s.options.schema = true;
        self.subsumes_at(a, b, &mut s) || s.inexact
    }

    /// Go's trim profile selects defaults on both sides.
    pub(crate) fn subsumes_defaults(&mut self, a: VertexId, b: VertexId) -> bool {
        self.subsumes_at(
            a,
            b,
            &mut Sub {
                left_default: true,
                ..Sub::default()
            },
        )
    }

    /// Go's Simplify profile selects defaults only on the left.
    pub(super) fn simplifies(&mut self, a: VertexId, b: VertexId) -> bool {
        let mut s = Sub {
            left_default: true,
            ..Sub::default()
        };
        s.options.raw = true;
        self.subsumes_at(a, b, &mut s)
    }

    fn subsumes_at(&mut self, a: VertexId, b: VertexId, s: &mut Sub) -> bool {
        let key = (self.resolved(a), self.resolved(b));
        if a == b || key.0 == key.1 || !s.active.insert(key) {
            return true;
        }
        let r = crate::grow_stack(|| self.subsumes_pair(a, b, s));
        s.active.remove(&key);
        r
    }

    fn subsumes_pair(&mut self, a: VertexId, b: VertexId, s: &mut Sub) -> bool {
        let left = self.disjuncts(a, s.left_default);
        let right = self.disjuncts(b, s.options.defaults());
        if let Some(ys) = right {
            if let Some(xs) = left {
                // In raw mode each default on the right must match a default
                // on the left. Selecting the defaults removes their marks.
                return ys.iter().all(|&(y, yd)| {
                    xs.iter()
                        .any(|&(x, xd)| (!yd || xd) && self.subsumes_at(x, y, s))
                });
            }
            // Go checks struct and list markers before comparing scalar unions.
            let wa = self.resolved(a);
            let x = self.eng.store.v(wa);
            if ys.len() > 1 {
                if x.is_list {
                    return s.fail(Failure::List(b));
                }
                if x.is_struct {
                    return false;
                }
            }
            return ys.into_iter().all(|(y, _)| self.subsumes_at(a, y, s));
        }
        if let Some(xs) = left {
            return xs.into_iter().any(|(x, _)| self.subsumes_at(x, b, s));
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
        if ka == Kind::LIST && kb != Kind::LIST {
            return s.fail(Failure::List(b));
        }
        if (kb | ka) != ka {
            return false;
        }
        if ka == Kind::FUNC {
            return self.function_subsumes(a, b, s);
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
            return self.list_subsumes(a, b, s);
        }
        true
    }

    fn disjuncts(&mut self, v: VertexId, defaults: bool) -> Option<Vec<(VertexId, bool)>> {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        if !x.is_disjunction {
            return None;
        }
        let ds = x.disjunction_values();
        let selected = defaults && ds.iter().any(|d| d.mode == crate::DefaultMode::Is);
        Some(
            ds.into_iter()
                .filter_map(|d| {
                    let marked = d.mode == crate::DefaultMode::Is;
                    (!selected || marked)
                        .then(|| (self.eng.value_vertex(d.value), marked && !selected))
                })
                .collect(),
        )
    }

    // Under OpenLists, a list without an ellipsis can still grow.
    // ConcreteDefault closes only lists with an explicit ellipsis.
    fn list_closed(&mut self, v: VertexId, defaults: bool) -> bool {
        let w = self.resolved(v);
        self.eng.closed_vertex(w) || (defaults && self.eng.store.v(w).list_open)
    }

    // Like Go's ListTail, keep the constraint environment but omit the
    // parent so recursive references can share the original list.
    fn list_tail(&mut self, v: VertexId) -> VertexId {
        let w = self.resolved(v);
        self.list_constraint(w, super::Label::ANY_INDEX, None)
    }

    // Go's listVertices compares the common prefix, the extra elements,
    // and finally the constraints on both open tails.
    fn list_subsumes(&mut self, a: VertexId, b: VertexId, s: &mut Sub) -> bool {
        let (_, xs) = self.walk_members(a);
        let (_, ys) = self.walk_members(b);
        if xs.len() > ys.len() || !xs.iter().zip(&ys).all(|(&x, &y)| self.subsumes_at(x, y, s)) {
            return false;
        }
        let extra = &ys[xs.len()..];
        let closed = s.options.final_data
            || self.eng.store.v(b).evaluated_data()
            || self.list_closed(b, s.options.defaults());
        if closed && extra.is_empty() {
            return true;
        }
        // LeftDefault selects disjuncts only. An explicit tail on the
        // schema still constrains every extra element of a default list.
        if self.list_closed(a, false) {
            return false;
        }
        let tail = self.list_tail(a);
        if !extra.iter().all(|&y| self.subsumes_at(tail, y, s)) {
            return false;
        }
        closed || {
            let other = self.list_tail(b);
            self.subsumes_at(tail, other, s)
        }
    }

    /// Go's `subsumer.vertices` for two structs `x` and `y`.
    fn struct_subsumes(&mut self, x: VertexId, y: VertexId, s: &mut Sub) -> bool {
        let x_closed = !s.options.schema && self.closed_struct(x);
        if x_closed && !s.options.defaults() && !self.closed_struct(y) {
            return false;
        }
        let (fx, fy) = (self.fields(x), self.fields(y));
        let rank = |f: &crate::inspect::FieldInfo| match (f.required, f.optional) {
            (_, true) => 2,
            (true, _) => 1,
            _ => 0,
        };
        for a in &fx {
            if s.options.final_data && !a.label.is_regular() {
                continue;
            }
            let constraint = a.optional || a.required;
            if constraint && self.incomplete_kind(a.value) == Kind::TOP {
                continue;
            }
            let b = match fy.iter().find(|b| b.label == a.label) {
                Some(b) => {
                    if rank(a) < rank(b) {
                        return s.fail(Failure::Field(a.label, y));
                    }
                    b.value
                }
                None => {
                    if !constraint {
                        return s.fail(Failure::Absent(a.label));
                    }
                    if s.options.final_data || self.eng.store.v(y).evaluated_data() {
                        continue;
                    }
                    // Go: a field `y` does not accept is bottom there, so subsumed
                    // (`Vertex.Accept`: a closed struct accepts only what its patterns
                    // match, an open one anything).
                    let closed = self.closed_struct(y);
                    let wy = self.resolved(y);
                    match self.constraint_field(wy, a.label) {
                        Some(b) => b,
                        None if closed && a.label.is_regular() => continue,
                        // No value: `y` allows any, which `x`'s field does not.
                        None => return s.fail(Failure::Field(a.label, y)),
                    }
                }
            };
            if !self.subsumes_at(a.value, b, s) {
                return s.fail(Failure::Field(a.label, y));
            }
        }
        for b in &fy {
            if s.options.final_data && (!b.label.is_regular() || b.optional || b.required) {
                continue;
            }
            if fx.iter().any(|a| a.label == b.label) {
                continue;
            }
            let wx = self.resolved(x);
            if b.label.is_regular() && !self.eng.allows(wx, b.label) {
                if s.options.schema {
                    continue;
                }
                return s.fail(Failure::Extra(b.label));
            }
            if let Some(a) = self.constraint_field(wx, b.label)
                && !self.subsumes_at(a, b.value, s)
            {
                return false;
            }
        }
        self.patterns_subsume(x, y, x_closed, s)
    }

    /// Go's `subsumer.patterns`: the pattern constraints of `x` against those of `y`.
    fn patterns_subsume(&mut self, x: VertexId, y: VertexId, x_closed: bool, s: &mut Sub) -> bool {
        let final_data = s.options.final_data || self.eng.store.v(y).evaluated_data();
        let (px, py) = (self.patterns(x), self.patterns(y));
        if py.is_empty() {
            // Any field `x`'s patterns allow is bottom in a closed `y`.
            return px.is_empty() || final_data || self.closed_struct(y);
        }
        if px.len() > py.len() || (px.len() < py.len() && x_closed && !final_data) {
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
        let w = self.resolved(v);
        !self.eng.is_open_struct(w)
            || (self.eng.closed_recursive(w) && !self.eng.explicitly_open(w))
    }
}

impl Runtime {
    /// Go's `Value.Kind` checks the value itself before selecting a default.
    pub fn kind(&mut self, v: VertexId) -> Kind {
        self.eng.finalize(v);
        let w = self.eng.store.deref(v);
        let x = self.eng.store.v(w);
        if x.is_disjunction || self.eng.fault(w).is_some() {
            Kind::BOTTOM
        } else if x.is_list {
            Kind::LIST
        } else if x.is_struct {
            Kind::STRUCT
        } else if let Some(s) = &x.scalar
            && s.is_concrete_scalar()
        {
            s.scalar_kind()
        } else {
            Kind::BOTTOM
        }
    }

    /// Terminal errors count as concrete. Constraints and incomplete errors do not.
    pub fn is_concrete(&mut self, v: VertexId) -> bool {
        !self.kind(v).is_bottom()
            || self
                .eng
                .fault(v)
                .is_some_and(|(_, err)| !err.is_incomplete())
    }
}
