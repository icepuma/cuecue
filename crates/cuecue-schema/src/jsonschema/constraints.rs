//! The keyword table (Go's `constraints_gen.go`) and the generic and meta keywords
//! (`constraints_generic.go`, `constraints_meta.go`).

use cuecue_syntax::lexer::TokenKind as T;

use super::decode::{ALL_TYPES, Decoder, NUM_T, State};
use super::doc::{BOOL, FLOAT, INT, Kinds, LIST, NULL, NUMBER, STRING, STRUCT, V, kind_name};
use super::{Version, VersionSet, array, combinator, object, refs, scalar};
use crate::lit::go_quote;

pub(crate) type ConstraintFn = fn(&mut Decoder<'_, '_, '_>, &str, V, &mut State);

pub(crate) struct Constraint {
    pub(crate) phase: usize,
    pub(crate) versions: VersionSet,
    pub(crate) f: ConstraintFn,
}

pub(crate) const NUM_PHASES: usize = 5;

const ALL: VersionSet = VersionSet::ALL;
const OPENAPI: VersionSet = VersionSet::OPENAPI;
const OPENAPI_LIKE: VersionSet = VersionSet::OPENAPI_LIKE;
const K8S: VersionSet = VersionSet::K8S;
const K8S_API: VersionSet = VersionSet::K8S_API;
const fn from(v: Version) -> VersionSet {
    VersionSet::from(v)
}
const D6: Version = Version::Draft6;
const D7: Version = Version::Draft7;
const D2019: Version = Version::Draft2019_09;
const D2020: Version = Version::Draft2020_12;

macro_rules! c {
    ($phase:expr, $versions:expr, $f:expr) => {
        Constraint {
            phase: $phase,
            versions: $versions,
            f: $f,
        }
    };
}

/// The constraint for a keyword, if it is one.
#[allow(clippy::too_many_lines)]
pub(crate) fn lookup(key: &str) -> Option<Constraint> {
    Some(match key {
        "$anchor" => c!(1, from(D2019), todo),
        "$comment" => c!(1, from(D7), ignore),
        "$defs" => c!(2, ALL, add_definitions),
        "$dynamicAnchor" => c!(1, from(D2020), todo),
        "$dynamicRef" => c!(1, from(D2020), todo),
        "$id" => c!(1, from(D6), id),
        "$recursiveAnchor" => c!(1, VersionSet::between(D2019, D2020), todo),
        "$recursiveRef" => c!(1, VersionSet::between(D2019, D2020), todo),
        "$ref" => c!(2, ALL.or(OPENAPI).or(K8S_API), refs::constraint_ref),
        "$schema" => c!(0, ALL, schema),
        "$vocabulary" => c!(1, from(D2019), todo),
        "additionalItems" => c!(4, VersionSet::to(D2019), array::additional_items),
        "additionalProperties" => c!(3, ALL.or(OPENAPI_LIKE), object::additional_properties),
        "allOf" => c!(2, ALL.or(OPENAPI_LIKE), combinator::all_of),
        "anyOf" => c!(2, ALL.or(OPENAPI_LIKE), combinator::any_of),
        "const" => c!(1, from(D6), constant),
        "contains" => c!(2, from(D6), array::contains),
        "contentEncoding" | "contentMediaType" => c!(1, from(D7), ignore),
        "contentSchema" => c!(1, from(D2019), todo),
        "default" => c!(1, ALL.or(OPENAPI_LIKE), ignore),
        "definitions" => c!(2, ALL, add_definitions),
        "dependencies" => c!(2, ALL, object::dependencies),
        "dependentRequired" | "dependentSchemas" => c!(2, from(D2019), object::dependencies),
        "deprecated" => c!(1, from(D2019).or(OPENAPI), deprecated),
        "description" => c!(1, ALL.or(OPENAPI_LIKE), description),
        "discriminator" => c!(1, OPENAPI, todo),
        "else" => c!(2, from(D7), combinator::else_),
        "enum" => c!(1, ALL.or(OPENAPI_LIKE), enumeration),
        "example" => c!(1, OPENAPI_LIKE, todo),
        "examples" => c!(1, from(D6), examples),
        "exclusiveMaximum" => c!(1, ALL.or(OPENAPI_LIKE), scalar::exclusive_maximum),
        "exclusiveMinimum" => c!(1, ALL.or(OPENAPI_LIKE), scalar::exclusive_minimum),
        "externalDocs" => c!(1, OPENAPI_LIKE, todo),
        "format" => c!(1, ALL.or(OPENAPI_LIKE), scalar::format),
        "id" => c!(1, VersionSet::to(Version::Draft4), id),
        "if" => c!(2, from(D7), combinator::if_),
        "items" => c!(3, ALL.or(OPENAPI_LIKE), array::items),
        "maxContains" => c!(1, from(D2019), array::max_contains),
        "maxItems" => c!(1, ALL.or(OPENAPI_LIKE), array::max_items),
        "maxLength" => c!(1, ALL.or(OPENAPI_LIKE), scalar::max_length),
        "maxProperties" => c!(1, ALL.or(OPENAPI_LIKE), object::max_properties),
        "maximum" => c!(2, ALL.or(OPENAPI_LIKE), scalar::maximum),
        "minContains" => c!(1, from(D2019), array::min_contains),
        "minItems" => c!(1, ALL.or(OPENAPI_LIKE), array::min_items),
        "minLength" => c!(1, ALL.or(OPENAPI_LIKE), scalar::min_length),
        "minProperties" => c!(1, ALL.or(OPENAPI_LIKE), object::min_properties),
        "minimum" => c!(2, ALL.or(OPENAPI_LIKE), scalar::minimum),
        "multipleOf" => c!(1, ALL.or(OPENAPI_LIKE), scalar::multiple_of),
        "not" => c!(2, ALL.or(OPENAPI_LIKE), combinator::not),
        "nullable" => c!(1, OPENAPI_LIKE, nullable),
        "oneOf" => c!(2, ALL.or(OPENAPI_LIKE), combinator::one_of),
        "pattern" => c!(1, ALL.or(OPENAPI_LIKE), scalar::pattern),
        "patternProperties" => c!(2, ALL, object::pattern_properties),
        "prefixItems" => c!(2, from(D2020), array::prefix_items),
        "properties" => c!(2, ALL.or(OPENAPI_LIKE), object::properties),
        "propertyNames" => c!(2, from(D6), object::property_names),
        "readOnly" | "writeOnly" => c!(1, from(D7).or(OPENAPI), todo),
        "required" => c!(4, ALL.or(OPENAPI_LIKE), object::required),
        "then" => c!(2, from(D7), combinator::then),
        "title" => c!(1, ALL.or(OPENAPI_LIKE), title),
        "type" => c!(1, ALL.or(OPENAPI_LIKE), type_),
        "unevaluatedItems" => c!(1, from(D2019), todo),
        "unevaluatedProperties" => c!(3, from(D2019), object::unevaluated_properties),
        "uniqueItems" => c!(1, ALL.or(OPENAPI_LIKE), array::unique_items),
        "x-kubernetes-embedded-resource" => c!(1, K8S, object::embedded_resource),
        "x-kubernetes-group-version-kind" => c!(1, K8S_API, object::group_version_kind),
        "x-kubernetes-int-or-string" => c!(1, K8S, int_or_string),
        "x-kubernetes-list-map-keys"
        | "x-kubernetes-list-type"
        | "x-kubernetes-map-type"
        | "x-kubernetes-patch-merge-key"
        | "x-kubernetes-patch-strategy" => c!(1, K8S, ignore),
        "x-kubernetes-preserve-unknown-fields" => c!(1, K8S, object::preserve_unknown_fields),
        "x-kubernetes-validations" => c!(1, K8S, todo),
        "xml" => c!(1, OPENAPI, todo),
        _ => return None,
    })
}

fn todo(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, _s: &mut State) {
    if d.cfg.strict_features {
        d.errf(
            Some(n),
            format!("keyword {} not yet implemented", go_quote(key)),
        );
    }
}

fn ignore(_d: &mut Decoder<'_, '_, '_>, _key: &str, _n: V, _s: &mut State) {}

pub(crate) fn add_definitions(d: &mut Decoder<'_, '_, '_>, key: &str, n: V, s: &mut State) {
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
    }
    for (_, v) in d.doc.fields(n) {
        d.ensure_definition(v);
        d.schema(s, v);
    }
}

fn constant(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let x = d.const_value(n);
    d.add_all(s, x);
    let k = const_value_kind(d.doc.kind(n));
    s.info.allowed_types &= k;
    s.info.known_types &= k;
}

fn const_value_kind(k: Kinds) -> Kinds {
    if k & NUMBER != 0 { NUMBER } else { k }
}

fn deprecated(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    if d.bool_value(n) {
        s.info.deprecated = true;
    }
}

fn description(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    s.info.description = d.str_value(n).unwrap_or_default();
}

fn title(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    s.info.title = d.str_value(n).unwrap_or_default();
}

fn enumeration(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let mut a = Vec::new();
    let mut types = 0;
    for x in d.list_items("enum", n, true) {
        let mut kind = d.doc.kind(x);
        if kind == FLOAT && d.doc.is_integral(x) {
            kind |= INT;
        }
        if s.info.allowed_types & kind == 0 {
            continue;
        }
        a.push(d.const_value(x));
        types |= const_value_kind(d.doc.kind(x));
    }
    s.info.known_types &= types;
    s.info.allowed_types &= types;
    if let Some(x) = d.o.bin(T::Or, &a) {
        d.add_positioned(s, x);
    }
}

fn examples(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, _s: &mut State) {
    let k = d.doc.kind(n);
    if k != LIST {
        d.errf(
            Some(n),
            format!(
                "value of \"examples\" must be an array, found {}",
                kind_name(k)
            ),
        );
    }
}

fn nullable(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    if !d.bool_value(n) {
        return;
    }
    let null = d.o.null();
    d.o.set_pos(null);
    s.nullable = Some(null);
}

fn int_or_string(d: &mut Decoder<'_, '_, '_>, _key: &str, _n: V, s: &mut State) {
    let int = d.o.ident("int");
    d.add(s, NUM_T, int);
    s.info.allowed_types &= STRING | INT;
}

/// The kind a JSON Schema type name allows, or all types for an unknown name.
pub(crate) fn type_kind(name: &str) -> Kinds {
    match name {
        "null" => NULL,
        "boolean" => BOOL,
        "string" => STRING,
        "number" => NUMBER,
        "integer" => INT,
        "array" => LIST,
        "object" => STRUCT,
        _ => ALL_TYPES,
    }
}

fn type_(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let mut types: Kinds = 0;
    let mut set = |d: &mut Decoder<'_, '_, '_>, s: &mut State, n: V| {
        let Some(name) = d.str_value(n) else {
            d.errf(Some(n), "type value should be a string".into());
            return;
        };
        match name.as_str() {
            "null" | "boolean" | "string" | "number" | "integer" | "object" => {}
            "array" => s.is_array = true,
            _ => {
                d.errf(Some(n), format!("unknown type {}", d.doc.literal(n)));
                return;
            }
        }
        types |= type_kind(&name);
        if name == "integer" {
            let int = d.o.ident("int");
            d.add(s, NUM_T, int);
        }
    };
    match d.doc.kind(n) {
        STRING => set(d, s, n),
        LIST => {
            if s.version().is(OPENAPI_LIKE) {
                d.errf(
                    Some(n),
                    format!("value of \"type\" must be a string in {}", s.version()),
                );
                return;
            }
            for x in d.doc.items(n) {
                set(d, s, x);
            }
        }
        _ => {
            d.errf(
                Some(n),
                "value of \"type\" must be a string or list of strings".into(),
            );
        }
    }
    s.info.allowed_types &= types;
}

fn id(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let Some(u) = refs::resolve_uri(d, s, n) else {
        return;
    };
    if !u.fragment.is_empty() {
        if d.cfg.strict_features {
            d.errf(Some(n), "$id URI may not contain a fragment".into());
        }
        return;
    }
    d.frames[s.frame].id = Some(u);
}

fn schema(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    if !d.frames[s.frame].is_root && !s.version().is(from(D2019)) {
        d.errf(
            Some(n),
            format!(
                "$schema can only appear at the root in JSON Schema version {}",
                s.version()
            ),
        );
        return;
    }
    let Some(str) = d.str_value(n) else { return };
    match Version::parse(&str) {
        Err(e) => {
            d.errf(
                Some(n),
                format!("invalid $schema URL {}: {e}", go_quote(&str)),
            );
        }
        Ok(v) => {
            s.info.schema_version_present = true;
            s.info.schema_version = v;
            d.frames[s.frame].version = v;
        }
    }
}
