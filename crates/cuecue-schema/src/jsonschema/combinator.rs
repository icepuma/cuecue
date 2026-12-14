//! `allOf`, `anyOf`, `oneOf`, `not` and `if`/`then`/`else` (Go's `constraints_combinator.go`).

use std::collections::HashSet;

use cuecue_syntax::lexer::TokenKind as T;

use super::constraints::type_kind;
use super::decode::{Decoder, State};
use super::doc::{Kinds, LIST, STRUCT, V};

pub(crate) fn all_of(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let mut known: Kinds = 0;
    let items = d.list_items("allOf", n, false);
    if items.is_empty() {
        d.errf(Some(n), "allOf requires at least one subschema".into());
        return;
    }
    let mut a = Vec::new();
    for v in items {
        let (x, sub) = d.schema_state(s, v, s.info.allowed_types, |_| {});
        s.info.allowed_types &= sub.allowed_types;
        if sub.has_constraints {
            known |= sub.known_types;
            a.push(x);
        }
    }
    if a.is_empty() {
        return;
    }
    s.info.known_types &= known;
    let sr = d.schema_root(s);
    if a.len() == 1 || !closes_root(d, sr, s.pos, &mut HashSet::new(), s.preserve_unknown_fields) {
        for x in a {
            d.add_all(s, x);
        }
        return;
    }
    let count = d.o.int(a.len());
    let m = d.match_n(count, a);
    d.add_all(s, m);
}

/// Go's `closesRoot`: whether schema `n` disallows or constrains undeclared properties.
fn closes_root(
    d: &Decoder<'_, '_, '_>,
    root: usize,
    n: V,
    seen: &mut HashSet<V>,
    preserve: bool,
) -> bool {
    let doc = d.doc;
    if doc.kind(n) != STRUCT || seen.contains(&n) {
        return false;
    }
    let holder = seen.is_empty();
    seen.insert(n);
    let lookup = |k: &str| doc.lookup(n, k);
    let is_true = |v: Option<V>| v.and_then(|v| doc.as_bool(v)).unwrap_or(false);
    let additional = lookup("additionalProperties");
    if additional.is_some() && !is_true(additional) {
        return true;
    }
    if let Some(v) = lookup("unevaluatedProperties")
        && !holder
        && !is_true(Some(v))
    {
        return true;
    }
    let preserve = preserve || is_true(lookup("x-kubernetes-preserve-unknown-fields"));
    if d.cfg.open_only_when_explicit && !preserve && additional.is_none() {
        if let Some(typ) = lookup("type") {
            if type_kinds(d, typ) & STRUCT != 0 {
                return true;
            }
        } else if lookup("properties").is_some()
            || lookup("patternProperties").is_some()
            || lookup("required").is_some()
        {
            return true;
        }
    }
    if let Some(r) = lookup("$ref")
        && let Some(target) = super::refs::local_ref_target(d, root, r)
        && closes_root(d, root, target, seen, false)
    {
        return true;
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        let Some(subs) = lookup(key) else { continue };
        let items = if doc.kind(subs) == LIST {
            doc.items(subs)
        } else {
            Vec::new()
        };
        if key != "allOf" && items.len() > 1 {
            continue;
        }
        for i in items {
            if closes_root(d, root, i, seen, preserve) {
                return true;
            }
        }
    }
    false
}

/// Go's `typeKinds`: the kinds the `type` keyword value allows.
pub(crate) fn type_kinds(d: &Decoder<'_, '_, '_>, typ: V) -> Kinds {
    match d.doc.kind(typ) {
        super::doc::STRING => type_kind(d.doc.as_str(typ).unwrap_or("")),
        LIST => d
            .doc
            .items(typ)
            .into_iter()
            .map(|i| type_kind(d.doc.as_str(i).unwrap_or("")))
            .fold(0, |a, b| a | b),
        _ => super::decode::ALL_TYPES,
    }
}

pub(crate) fn any_of(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let (mut types, mut known): (Kinds, Kinds) = (0, 0);
    let items = d.list_items("anyOf", n, false);
    if items.is_empty() {
        d.errf(Some(n), "anyOf requires at least one subschema".into());
        return;
    }
    let mut a = Vec::new();
    for v in items {
        let (x, sub) = d.schema_state(s, v, s.info.allowed_types, |_| {});
        if sub.allowed_types == 0 {
            continue;
        }
        types |= sub.allowed_types;
        known |= sub.known_types;
        a.push(x);
    }
    if a.is_empty() {
        s.info.allowed_types = 0;
        return;
    }
    if a.len() == 1 {
        d.add_all(s, a[0]);
        return;
    }
    s.info.allowed_types &= types;
    s.info.known_types &= known;
    let one = d.o.int(1);
    let ge = d.o.unary(T::Geq, one);
    let m = d.match_n(ge, a);
    d.add_all(s, m);
}

pub(crate) fn one_of(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let (mut types, mut known): (Kinds, Kinds) = (0, 0);
    let mut needs_constraint = false;
    let items = d.list_items("oneOf", n, false);
    if items.is_empty() {
        d.errf(Some(n), "oneOf requires at least one subschema".into());
        return;
    }
    let mut a = Vec::new();
    for v in items {
        let (x, sub) = d.schema_state(s, v, s.info.allowed_types, |_| {});
        if sub.allowed_types == 0 {
            continue;
        }
        if sub.has_constraints || types & sub.allowed_types != 0 {
            needs_constraint = true;
        }
        types |= sub.allowed_types;
        known |= sub.known_types;
        a.push(x);
    }
    s.info.allowed_types &= types;
    if !a.is_empty() && needs_constraint {
        s.info.known_types &= known;
        if a.len() == 1 {
            d.add_all(s, a[0]);
            return;
        }
        let one = d.o.int(1);
        let m = d.match_n(one, a);
        d.add_all(s, m);
    }
}

pub(crate) fn not(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let sub = d.schema(s, n);
    let zero = d.o.int(0);
    let m = d.match_n(zero, vec![sub]);
    d.add_all(s, m);
}

pub(crate) fn if_(_d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    s.if_constraint = Some(n);
}

pub(crate) fn then(_d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    s.then_constraint = Some(n);
}

pub(crate) fn else_(_d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    s.else_constraint = Some(n);
}

/// Go's `constraintIfThenElse`.
pub(crate) fn if_then_else(d: &mut Decoder<'_, '_, '_>, s: &mut State) {
    let Some(if_n) = s.if_constraint else { return };
    if s.then_constraint.is_none() && s.else_constraint.is_none() {
        return;
    }
    let (if_expr, if_sub) = d.schema_state(s, if_n, s.info.allowed_types, |_| {});
    let then_expr = match s.then_constraint {
        Some(t) => {
            d.schema_state(s, t, s.info.allowed_types & if_sub.allowed_types, |_| {})
                .0
        }
        None => d.o.top(),
    };
    let else_expr = match s.else_constraint {
        Some(e) => d.schema_state(s, e, s.info.allowed_types, |_| {}).0,
        None => d.o.top(),
    };
    let c =
        d.o.call_ident("matchIf", vec![if_expr, then_expr, else_expr]);
    d.add_all(s, c);
}
