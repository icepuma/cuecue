//! Object keywords (Go's `constraints_object.go`).

use cuecue_format::{Constraint, Node, NodeId, Pos, RelPos};
use cuecue_syntax::lexer::TokenKind as T;

use super::decode::{ALL_TYPES, Decoder, OBJECT_T, Openness, State};
use super::doc::{BOOL, LIST, STRING, STRUCT, V, kind_name};
use super::{Version, refs};
use crate::lit::{go_quote, is_valid_ident};
use crate::path::{CuePath, Selector};

pub(crate) fn preserve_unknown_fields(
    d: &mut Decoder<'_, '_, '_>,
    _key: &str,
    n: V,
    s: &mut State,
) {
    if !d.bool_value(n) {
        d.errf(
            Some(n),
            "x-kubernetes-preserve-unknown-fields value may not be false".into(),
        );
        return;
    }
    s.preserve_unknown_fields = true;
}

pub(crate) fn group_version_kind(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) {
    let items = d.list_items(key, n, false);
    if items.len() != 1 {
        return;
    }
    let (mut group, mut version) = (String::new(), String::new());
    for (k, v) in d.doc.fields(items[0]) {
        if k.starts_with("x-") {
            continue;
        }
        match k {
            "group" => group = d.str_value(v).unwrap_or_default(),
            "kind" => s.k8s_resource_kind = d.str_value(v).unwrap_or_default(),
            "version" => version = d.str_value(v).unwrap_or_default(),
            _ => {
                d.errf(
                    Some(v),
                    format!(
                        "unknown field {} in x-kubernetes-group-version-kind item",
                        go_quote(k)
                    ),
                );
            }
        }
    }
    if s.k8s_resource_kind.is_empty() || version.is_empty() {
        d.errf(
            Some(n),
            "x-kubernetes-group-version-kind needs both kind and version fields".into(),
        );
    }
    s.k8s_api_version = if group.is_empty() {
        version
    } else {
        format!("{group}/{version}")
    };
}

fn push_elt(d: &mut Decoder<'_, '_, '_>, obj: NodeId, x: NodeId) {
    if let Some(elts) = d.o.struct_elts_mut(obj) {
        elts.push(x);
    }
}

fn elts(d: &Decoder<'_, '_, '_>, obj: NodeId) -> Vec<NodeId> {
    d.o.struct_elts(obj).cloned().unwrap_or_default()
}

pub(crate) fn additional_properties(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) {
    let kind = d.doc.kind(n);
    if s.pattern_skipped && (kind != BOOL || !d.bool_value(n)) {
        d.schema(s, n);
        return;
    }
    match kind {
        BOOL => {
            if d.bool_value(n) {
                s.openness = Openness::ExplicitlyOpen;
            } else {
                if s.version() == Version::KubernetesCrd {
                    d.errf(
                        Some(n),
                        "additionalProperties may not be set to false in a CRD schema".into(),
                    );
                    return;
                }
                s.openness = Openness::ExplicitlyClosed;
            }
            d.object(s, n);
        }
        STRUCT => {
            let obj = d.object(s, n);
            if elts(d, obj).is_empty() {
                let string = d.o.ident("string");
                let label = d.o.list(vec![string]);
                let value = d.schema(s, n);
                let f = d.o.field(label, Constraint::None, value);
                push_elt(d, obj, f);
                s.openness = Openness::AllFieldsCovered;
                return;
            }
            let mut existing = Vec::new();
            for p in s.patterns.clone() {
                let x = d.o.string(&p);
                existing.push(d.o.unary(T::NMat, x));
            }
            existing.extend(d.exclude_fields(&elts(d, obj)));
            if existing.is_empty() {
                existing.push(d.o.ident("string"));
            }
            let (expr, _) = d.schema_state(s, n, ALL_TYPES, |i| i.preserve_unknown_fields = false);
            let cond = d.o.bin(T::And, &existing).unwrap_or(expr);
            let label = d.o.list(vec![cond]);
            let f = d.o.field(label, Constraint::None, expr);
            let st = d.o.struct_(vec![f]);
            let e = embed_struct(d, st);
            push_elt(d, obj, e);
            s.openness = Openness::AllFieldsCovered;
        }
        _ => {
            d.errf(
                Some(n),
                format!("value of {} must be an object or boolean", go_quote(key)),
            );
            return;
        }
    }
    s.has_additional_properties = true;
}

pub(crate) fn unevaluated_properties(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) {
    if declare_evaluated(d, key, n, s) {
        additional_properties(d, key, n, s);
    } else {
        d.schema(s, n);
    }
}

fn declare_evaluated(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) -> bool {
    if d.doc.lookup(s.pos, "additionalProperties").is_some() {
        return false;
    }
    if d.doc.kind(n) == BOOL && d.bool_value(n) {
        return true;
    }
    if s.pattern_skipped {
        return false;
    }
    let root = d.schema_root(s);
    let mut ev = EvaluatedProps {
        root,
        root_pos: s.pos,
        names: Vec::new(),
        patterns: Vec::new(),
        all: false,
        inexact: None,
        unknown: None,
        seen: vec![s.pos],
    };
    ev.add_applicators(d, s.pos);
    if let Some(blocker) = ev.unknown.clone().or_else(|| ev.inexact.clone())
        && d.cfg.strict_features
    {
        d.errf(
            Some(n),
            format!(
                "keyword {} not yet implemented in combination with {blocker}",
                go_quote(key)
            ),
        );
        return false;
    }
    if ev.unknown.is_some() || ev.all {
        return false;
    }
    let obj = d.object(s, n);
    let mut declared: Vec<String> = elts(d, obj)
        .into_iter()
        .filter_map(|e| match d.o.node(e) {
            Node::Field(f) => f.label.and_then(|l| d.o.label_name(l)),
            _ => None,
        })
        .collect();
    for name in ev.names {
        if declared.contains(&name) {
            continue;
        }
        let label = d.o.string(&name);
        let top = d.o.top();
        let f = d.o.field(label, Constraint::Optional, top);
        declared.push(name);
        push_elt(d, obj, f);
    }
    for p in ev.patterns {
        if !s.patterns.contains(&p) {
            let top = d.o.top();
            add_pattern(d, s, obj, &p, top);
        }
    }
    true
}

struct EvaluatedProps {
    root: usize,
    root_pos: V,
    names: Vec<String>,
    patterns: Vec<String>,
    all: bool,
    inexact: Option<String>,
    unknown: Option<String>,
    seen: Vec<V>,
}

impl EvaluatedProps {
    fn add_applicators(&mut self, d: &Decoder<'_, '_, '_>, n: V) {
        for (key, v) in d.doc.fields(n) {
            match key {
                "$ref" => match refs::local_ref_target(d, self.root, v) {
                    Some(t) => self.add_schema(d, t),
                    None => {
                        if self.unknown.is_none() {
                            self.unknown = Some(format!("{}: {}", go_quote(key), d.doc.literal(v)));
                        }
                    }
                },
                "$dynamicRef" | "$recursiveRef" => {
                    self.unknown.get_or_insert_with(|| go_quote(key));
                }
                "allOf" | "anyOf" | "oneOf" => {
                    if key != "allOf" {
                        self.inexact.get_or_insert_with(|| go_quote(key));
                    }
                    for i in d.doc.items(v) {
                        self.add_schema(d, i);
                    }
                }
                "if" | "then" | "else" => {
                    self.inexact.get_or_insert_with(|| go_quote(key));
                    self.add_schema(d, v);
                }
                "dependentSchemas" | "dependencies" => {
                    for (_, x) in d.doc.fields(v) {
                        if d.doc.kind(x) == LIST {
                            continue;
                        }
                        self.inexact.get_or_insert_with(|| go_quote(key));
                        self.add_schema(d, x);
                    }
                }
                _ => {}
            }
        }
    }

    fn add_schema(&mut self, d: &Decoder<'_, '_, '_>, n: V) {
        if d.doc.kind(n) != STRUCT || self.seen.contains(&n) {
            return;
        }
        self.seen.push(n);
        for (key, v) in d.doc.fields(n) {
            match key {
                "$id" => {
                    if n != self.root_pos {
                        self.unknown
                            .get_or_insert_with(|| "a nested \"$id\"".to_owned());
                    }
                }
                "properties" => {
                    for (name, _) in d.doc.fields(v) {
                        self.names.push(name.to_owned());
                    }
                }
                "patternProperties" => {
                    for (p, _) in d.doc.fields(v) {
                        if cuecue_stdlib::text::regexp::valid(p).is_err() {
                            self.unknown.get_or_insert_with(|| {
                                format!("{}: {}", go_quote(key), go_quote(p))
                            });
                            continue;
                        }
                        self.patterns.push(p.to_owned());
                    }
                }
                "additionalProperties" | "unevaluatedProperties" => self.all = true,
                _ => {}
            }
        }
        self.add_applicators(d, n);
    }
}

/// Go's `embedStruct`.
fn embed_struct(d: &mut Decoder<'_, '_, '_>, st: NodeId) -> NodeId {
    let e = d.o.embed(st);
    let es = elts(d, st);
    if let [f] = es[..] {
        let cs = d.o.comments(f);
        d.o.set_rel(f, RelPos::NoSpace);
        if !cs.is_empty() {
            d.o.set_comments(e, cs);
            d.o.set_comments(f, Vec::new());
        }
        if let Node::Field(fd) = d.o.node(f)
            && let Some(l) = fd.label
        {
            d.o.set_rel(l, RelPos::NoSpace);
        }
    }
    if let Node::Struct { lbrace, rbrace, .. } = d.o.node_mut(st) {
        *lbrace = Pos::rel_only(RelPos::Newline);
        *rbrace = Pos::rel_only(RelPos::NoSpace);
    }
    e
}

pub(crate) fn dependencies(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) {
    let (allow_schemas, allow_required, want) = match key {
        "dependencies" => (true, true, "an array of strings, an object, or a boolean"),
        "dependentSchemas" => (true, false, "an object or boolean"),
        _ => (false, true, "an array of strings"),
    };
    let k = d.doc.kind(n);
    if k != STRUCT {
        d.errf(
            Some(n),
            format!(
                "{} expected an object, found {}",
                go_quote(key),
                kind_name(k)
            ),
        );
        return;
    }
    let obj = d.object(s, n);
    let mut count = 0;
    'entries: for (entry, v) in d.doc.fields(n) {
        let ident;
        let label;
        let mut alias = None;
        if is_valid_ident(entry) {
            ident = d.o.ident(entry);
            label = d.o.ident(entry);
        } else {
            let name = format!("_t{count}");
            count += 1;
            ident = d.o.ident(&name);
            let id2 = d.o.ident(&name);
            let str = d.o.string(entry);
            if d.cfg.alias_v2 {
                label = str;
                alias = Some(d.o.push(Node::PostfixAlias {
                    tilde: Pos::NONE,
                    label: None,
                    field: id2,
                }));
            } else {
                label = d.o.push(Node::Alias {
                    ident: id2,
                    expr: str,
                });
            }
        }
        let top = d.o.top();
        let f = d.o.field(label, Constraint::Optional, top);
        if let Node::Field(fd) = d.o.node_mut(f) {
            fd.alias = alias;
        }
        push_elt(d, obj, f);
        let vk = d.doc.kind(v);
        let consequence = if vk == LIST && allow_required {
            let mut req = Vec::new();
            for i in d.doc.items(v) {
                let Some(name) = d.str_value(i) else {
                    continue 'entries;
                };
                let l = d.o.string(&name);
                let t = d.o.top();
                req.push(d.o.field(l, Constraint::Required, t));
            }
            d.o.struct_raw(req)
        } else if (vk == STRUCT || vk == BOOL) && allow_schemas {
            let x = d.schema(s, v);
            if matches!(d.o.node(x), Node::Struct { .. }) {
                x
            } else {
                let e = d.o.embed(x);
                d.o.struct_raw(vec![e])
            }
        } else {
            d.errf(
                Some(v),
                format!(
                    "value of {} in {} must be {want}, found {}",
                    go_quote(entry),
                    go_quote(key),
                    kind_name(vk)
                ),
            );
            continue;
        };
        let bottom = d.o.push(Node::Bottom { pos: Pos::NONE });
        let cond = d.o.binary(T::Neq, ident, bottom);
        let clause = d.o.push(Node::If {
            pos: Pos::NONE,
            cond,
        });
        let c = d.o.push(Node::Comprehension {
            clauses: vec![clause],
            value: consequence,
            fallback: None,
        });
        push_elt(d, obj, c);
    }
    let empty = d.o.struct_raw(Vec::new());
    push_elt(d, obj, empty);
}

pub(crate) fn max_properties(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let f = d.o.pkg_sel("struct", "MaxFields");
    let u = d.uint(n);
    let c = d.o.call(f, vec![u]);
    d.add(s, OBJECT_T, c);
}

pub(crate) fn min_properties(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let f = d.o.pkg_sel("struct", "MinFields");
    let u = d.uint(n);
    let c = d.o.call(f, vec![u]);
    d.add(s, OBJECT_T, c);
}

pub(crate) fn pattern_properties(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let k = d.doc.kind(n);
    if k != STRUCT {
        d.errf(
            Some(n),
            format!(
                "value of \"patternProperties\" must be an object, found {}",
                kind_name(k)
            ),
        );
    }
    let obj = d.object(s, n);
    for (key, v) in d.doc.fields(n) {
        if !d.check_regexp(v, key) {
            s.pattern_skipped = true;
            continue;
        }
        let x = d.schema(s, v);
        add_pattern(d, s, obj, key, x);
    }
}

fn add_pattern(
    d: &mut Decoder<'_, '_, '_>,
    s: &mut State,
    obj: NodeId,
    pattern: &str,
    value: NodeId,
) {
    s.patterns.push(pattern.to_owned());
    let p = d.o.string(pattern);
    let m = d.o.unary(T::Mat, p);
    let label = d.o.list(vec![m]);
    let f = d.o.field(label, Constraint::None, value);
    let st = d.o.struct_(vec![f]);
    let e = embed_struct(d, st);
    d.o.set_rel(e, RelPos::NewSection);
    push_elt(d, obj, e);
}

pub(crate) fn embedded_resource(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let path = CuePath(vec![Selector::Hidden("_embeddedResource".into())]);
    let obj = d.object(s, n);
    let mut fields = Vec::new();
    for (name, c, val) in [
        ("apiVersion", Constraint::Required, "string"),
        ("kind", Constraint::Required, "string"),
    ] {
        let l = d.o.ident(name);
        let v = d.o.ident(val);
        fields.push(d.o.field(l, c, v));
    }
    let l = d.o.ident("metadata");
    let el = d.o.ellipsis(None);
    let v = d.o.struct_(vec![el]);
    fields.push(d.o.field(l, Constraint::Optional, v));
    let st = d.o.struct_(fields);
    d.builder.put(&path, st, None);
    match d.builder.get_ref(&mut d.o, &path) {
        Err(e) => {
            d.errf(
                Some(n),
                format!("cannot get reference to embedded resource definition: {e}"),
            );
        }
        Ok(r) => {
            let e = d.o.embed(r);
            push_elt(d, obj, e);
        }
    }
    s.info.allowed_types &= STRUCT;
}

pub(crate) fn properties(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let obj = d.object(s, n);
    let k = d.doc.kind(n);
    if k != STRUCT {
        d.errf(
            Some(n),
            format!("\"properties\" expected an object, found {}", kind_name(k)),
        );
    }
    let (mut has_kind, mut has_api_version) = (false, false);
    for (key, v) in d.doc.fields(n) {
        let name = d.o.string(key);
        let (expr, info) = d.schema_state(s, v, ALL_TYPES, |i| i.preserve_unknown_fields = false);
        let mut c = Constraint::Optional;
        let mut value = expr;
        if !s.k8s_resource_kind.is_empty() && key == "kind" {
            c = Constraint::None;
            value = d.o.string(&s.k8s_resource_kind.clone());
            has_kind = true;
        }
        if !s.k8s_api_version.is_empty() && key == "apiVersion" {
            c = Constraint::None;
            value = d.o.string(&s.k8s_api_version.clone());
            has_api_version = true;
        }
        let f = d.o.field(name, c, value);
        if let Some(doc) = d.comment(&info) {
            if !elts(d, obj).is_empty() {
                d.o.set_rel(doc, RelPos::NewSection);
            }
            d.o.set_comments(f, vec![doc]);
        }
        if info.deprecated {
            if matches!(d.o.node(expr), Node::Struct { .. }) {
                let top = d.o.top();
                let label = d.o.string(key);
                let tagged = d.o.field(label, Constraint::None, top);
                let a = d.o.attr("@deprecated()");
                if let Node::Field(fd) = d.o.node_mut(tagged) {
                    fd.attrs.push(a);
                }
                push_elt(d, obj, tagged);
            } else {
                let a = d.o.attr("@deprecated()");
                if let Node::Field(fd) = d.o.node_mut(f) {
                    fd.attrs.push(a);
                }
            }
        }
        push_elt(d, obj, f);
    }
    if !s.k8s_api_version.is_empty() && !has_api_version {
        let l = d.o.string("apiVersion");
        let v = d.o.string(&s.k8s_api_version.clone());
        let f = d.o.field(l, Constraint::None, v);
        push_elt(d, obj, f);
    }
    if !s.k8s_resource_kind.is_empty() && !has_kind {
        let l = d.o.string("kind");
        let v = d.o.string(&s.k8s_resource_kind.clone());
        let f = d.o.field(l, Constraint::None, v);
        push_elt(d, obj, f);
    }
    s.has_properties = true;
}

pub(crate) fn property_names(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let (names, _) = d.schema_state(s, n, STRING, |_| {});
    if !d.o.is_top(names) {
        let label = d.o.list(vec![names]);
        let top = d.o.top();
        let f = d.o.field(label, Constraint::None, top);
        let x = d.o.struct_(vec![f]);
        d.add(s, OBJECT_T, x);
    }
}

pub(crate) fn required(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let k = d.doc.kind(n);
    if k != LIST {
        d.errf(
            Some(n),
            format!(
                "value of \"required\" must be list of strings, found {}",
                kind_name(k)
            ),
        );
        return;
    }
    let obj = d.object(s, n);
    for x in d.list_items("required", n, true) {
        let Some(name) = d.str_value(x) else { continue };
        let existing = elts(d, obj).into_iter().rev().find(|&e| match d.o.node(e) {
            Node::Field(f) => f.label.and_then(|l| d.o.label_name(l)).as_deref() == Some(&name),
            _ => false,
        });
        match existing {
            None => {
                let l = d.o.string(&name);
                let t = d.o.top();
                let f = d.o.field(l, Constraint::Required, t);
                push_elt(d, obj, f);
            }
            Some(f) => {
                if let Node::Field(fd) = d.o.node(f)
                    && fd.constraint == Constraint::Required
                {
                    d.errf(
                        Some(x),
                        format!("duplicate required field {}", go_quote(&name)),
                    );
                }
                if let Node::Field(fd) = d.o.node_mut(f) {
                    fd.constraint = Constraint::Required;
                }
            }
        }
    }
}
