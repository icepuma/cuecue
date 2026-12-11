//! Array keywords (Go's `constraints_array.go`).

use cuecue_format::{Constraint, Node, NodeId};
use cuecue_syntax::lexer::TokenKind as T;

use super::decode::{ARRAY_T, Decoder, State};
use super::doc::{BOOL, LIST, STRUCT, V};
use super::{Version, VersionSet};

pub(crate) fn additional_items(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let elem = match d.doc.kind(n) {
        BOOL => {
            let b = d.bool_value(n);
            d.bool_schema(b)
        }
        STRUCT => d.schema(s, n),
        _ => {
            d.errf(
                Some(n),
                "value of \"additionalItems\" must be an object or boolean".into(),
            );
            return;
        }
    };
    if !has_list_prefix(s) || !s.list_items_is_array {
        return;
    }
    set_additional_items(d, elem, s);
}

fn has_list_prefix(s: &State) -> bool {
    s.list.is_some() || s.list_struct.is_some()
}

fn set_additional_items(d: &mut Decoder<'_, '_, '_>, elem: NodeId, s: &mut State) {
    if s.list_struct.is_some() {
        set_additional_items_struct(d, elem, s);
        return;
    }
    let Some(list) = s.list else { return };
    let Node::List { elts, .. } = d.o.node(list) else {
        return;
    };
    let Some(&last) = elts.last() else { return };
    if d.is_error_call(elem) {
        if let Node::List { elts, .. } = d.o.node_mut(list) {
            elts.pop();
        }
        return;
    }
    if d.o.is_top(elem) {
        return;
    }
    if let Node::Ellipsis { ty, .. } = d.o.node_mut(last) {
        *ty = Some(elem);
    }
}

fn set_additional_items_struct(d: &mut Decoder<'_, '_, '_>, elem: NodeId, s: &mut State) {
    if d.o.is_top(elem) {
        return;
    }
    if d.is_error_call(elem) {
        let f = d.o.pkg_sel("list", "MaxItems");
        let a = d.o.int(s.list_prefix_len);
        let c = d.o.call(f, vec![a]);
        d.add(s, ARRAY_T, c);
        return;
    }
    let a = d.o.int(s.list_prefix_len);
    let ge = d.o.unary(T::Geq, a);
    let label = d.o.list(vec![ge]);
    let f = d.o.field(label, Constraint::None, elem);
    if let Some(ls) = s.list_struct
        && let Some(elts) = d.o.struct_elts_mut(ls)
    {
        elts.push(f);
    }
}

pub(crate) fn min_contains(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    match d.doc.as_u64(n) {
        Ok(p) => s.min_contains = Some(p),
        Err(()) => {
            d.errf(
                Some(n),
                "value of \"minContains\" must be a non-negative integer value".into(),
            );
        }
    }
}

pub(crate) fn max_contains(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    match d.doc.as_u64(n) {
        Ok(p) => s.max_contains = Some(p),
        Err(()) => {
            d.errf(
                Some(n),
                "value of \"maxContains\" must be a non-negative integer value".into(),
            );
        }
    }
}

pub(crate) fn contains(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let f = d.o.pkg_sel("list", "MatchN");
    let x = d.schema(s, n);
    let min = d.o.int(s.min_contains.unwrap_or(1));
    let mut c = d.o.unary(T::Geq, min);
    if let Some(max) = s.max_contains {
        let max = d.o.int(max);
        let le = d.o.unary(T::Leq, max);
        c = d.o.binary(T::And, c, le);
    }
    d.o.clear_rel(x);
    let call = d.o.call(f, vec![c, x]);
    d.add(s, ARRAY_T, call);
}

pub(crate) fn items(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) {
    match d.doc.kind(n) {
        STRUCT | BOOL => {
            let elem = d.schema(s, n);
            d.o.clear_rel(elem);
            if has_list_prefix(s) {
                set_additional_items(d, elem, s);
            } else {
                let e = d.o.ellipsis(Some(elem));
                let l = d.o.list(vec![e]);
                d.add(s, ARRAY_T, l);
            }
            s.has_items = true;
        }
        LIST => {
            if !s.version().is(VersionSet::to(Version::Draft2019_09)) {
                d.errf(
                    Some(n),
                    format!(
                        "from version {} onwards, the value of \"items\" must be an object or a boolean",
                        Version::Draft2020_12
                    ),
                );
                return;
            }
            s.list_items_is_array = true;
            prefix_items(d, key, n, s);
        }
        _ => {}
    }
}

pub(crate) fn prefix_items(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) {
    if d.doc.kind(n) != LIST {
        d.errf(Some(n), "value of \"prefixItems\" must be an array".into());
    }
    let mut a = Vec::new();
    for x in d.list_items(key, n, true) {
        let v = d.schema(s, x);
        d.o.clear_rel(v);
        a.push(v);
    }
    s.list_prefix_len = a.len();
    let mut lit = a.len();
    if lit as u64 >= s.min_items {
        lit = usize::try_from(s.min_items).unwrap_or(usize::MAX);
        remove_min_items(d, s);
    }
    let mut elts = a[..lit].to_vec();
    elts.push(d.o.ellipsis(None));
    let list = d.o.list(elts);
    s.list = Some(list);
    if lit == a.len() {
        d.add(s, ARRAY_T, list);
        return;
    }
    let mut decls = vec![d.o.embed(list)];
    for (i, &x) in a.iter().enumerate().skip(lit) {
        let idx = d.o.int(i);
        let label = d.o.list(vec![idx]);
        decls.push(d.o.field(label, Constraint::None, x));
    }
    let ls = d.o.struct_raw(decls);
    s.list_struct = Some(ls);
    d.add(s, ARRAY_T, ls);
}

fn remove_min_items(_d: &mut Decoder<'_, '_, '_>, s: &mut State) {
    let Some(e) = s.min_items_expr.take() else {
        return;
    };
    s.types[ARRAY_T].constraints.retain(|&x| x != e);
}

pub(crate) fn max_items(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let f = d.o.pkg_sel("list", "MaxItems");
    let u = d.uint(n);
    d.o.clear_rel(u);
    let c = d.o.call(f, vec![u]);
    d.add(s, ARRAY_T, c);
}

pub(crate) fn min_items(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let p = d.doc.as_u64(n).unwrap_or_else(|()| {
        d.errf(Some(n), "invalid uint".into());
        0
    });
    s.min_items = p;
    if p == 0 {
        let e = d.o.ellipsis(None);
        let l = d.o.list(vec![e]);
        d.add(s, ARRAY_T, l);
        return;
    }
    let f = d.o.pkg_sel("list", "MinItems");
    let u = d.uint(n);
    d.o.clear_rel(u);
    let c = d.o.call(f, vec![u]);
    s.min_items_expr = Some(c);
    d.add(s, ARRAY_T, c);
}

pub(crate) fn unique_items(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    if d.bool_value(n) {
        if s.version().is(VersionSet::K8S) {
            d.errf(
                Some(n),
                "cannot set uniqueItems to true in a Kubernetes schema".into(),
            );
            return;
        }
        let f = d.o.pkg_sel("list", "UniqueItems");
        let c = d.o.call(f, Vec::new());
        d.add(s, ARRAY_T, c);
    }
}
