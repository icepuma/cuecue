//! Number, string and `format` keywords (Go's `constraints_number.go`, `constraints_string.go`,
//! `constraints_format.go`).

use cuecue_syntax::lexer::TokenKind as T;

use super::decode::{Decoder, NUM_T, STRING_T, State};
use super::doc::{BOOL, V};
use super::{Version, VersionSet};
use crate::lit::go_quote;

pub(crate) fn exclusive_maximum(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    if d.doc.kind(n) == BOOL {
        s.exclusive_max = true;
        return;
    }
    let x = d.number(n);
    let u = d.o.unary(T::Lss, x);
    d.add(s, NUM_T, u);
}

pub(crate) fn exclusive_minimum(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    if d.doc.kind(n) == BOOL {
        s.exclusive_min = true;
        return;
    }
    let x = d.number(n);
    let u = d.o.unary(T::Gtr, x);
    d.add(s, NUM_T, u);
}

pub(crate) fn minimum(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let op = if s.exclusive_min { T::Gtr } else { T::Geq };
    let x = d.number(n);
    let u = d.o.unary(op, x);
    d.add(s, NUM_T, u);
}

pub(crate) fn maximum(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let op = if s.exclusive_max { T::Lss } else { T::Leq };
    let x = d.number(n);
    let u = d.o.unary(op, x);
    d.add(s, NUM_T, u);
}

pub(crate) fn multiple_of(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let multiple = d.number(n);
    if !d.doc.as_f64(n).is_some_and(|f| f > 0.0) {
        let lit = d.doc.literal(n);
        d.errf(
            Some(n),
            format!("\"multipleOf\" value must be > 0; found {lit}"),
        );
    }
    let f = d.o.pkg_sel("math", "MultipleOf");
    let c = d.o.call(f, vec![multiple]);
    d.add(s, NUM_T, c);
}

pub(crate) fn max_length(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let max = d.uint(n);
    let f = d.o.pkg_sel("strings", "MaxRunes");
    let c = d.o.call(f, vec![max]);
    d.add(s, STRING_T, c);
}

pub(crate) fn min_length(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let min = d.uint(n);
    let f = d.o.pkg_sel("strings", "MinRunes");
    let c = d.o.call(f, vec![min]);
    d.add(s, STRING_T, c);
}

pub(crate) fn pattern(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let Some(str) = d.str_value(n) else { return };
    if !d.check_regexp(n, &str) {
        return;
    }
    let text = d.doc.literal(n);
    let x = d.o.lit(T::String, &text);
    let u = d.o.unary(T::Mat, x);
    d.add(s, STRING_T, u);
}

enum Fmt {
    Todo,
    Sel(&'static str, &'static str),
    Date,
    Num(&'static str),
}

fn format_info(name: &str) -> Option<(VersionSet, Fmt)> {
    use Fmt::{Date, Num, Sel, Todo};
    const ALL: VersionSet = VersionSet::ALL;
    const OA: VersionSet = VersionSet::OPENAPI;
    const K8S: VersionSet = VersionSet::K8S;
    let from = VersionSet::from;
    let all = ALL.or(OA).or(K8S);
    Some(match name {
        "binary" | "data" => (OA, Todo),
        "bsonobjectid" | "cidr" | "creditcard" | "hexcolor" | "isbn" | "isbn10" | "isbn13"
        | "mac" | "rgbcolor" | "ssn" | "uuid3" | "uuid4" | "uuid5" => (K8S, Todo),
        "byte" | "password" => (OA.or(K8S), Todo),
        "date" => (from(Version::Draft7).or(OA).or(K8S), Date),
        "date-time" => (all, Sel("time", "Time")),
        "datetime" => (K8S, Sel("time", "Time")),
        "double" => (OA.or(K8S), Num("float64")),
        "duration" | "uuid" => (from(Version::Draft2019_09).or(K8S), Todo),
        "email" | "hostname" | "ipv4" | "ipv6" => (all, Todo),
        "float" => (OA.or(K8S), Num("float32")),
        "idn-email" | "idn-hostname" | "relative-json-pointer" | "time" => {
            (from(Version::Draft7), Todo)
        }
        "int32" => (OA.or(K8S), Num("int32")),
        "int64" => (OA.or(K8S), Num("int64")),
        "iri" => (from(Version::Draft7), Sel("net", "AbsURL")),
        "iri-reference" => (from(Version::Draft7), Sel("net", "URL")),
        "json-pointer" | "uri-template" => (from(Version::Draft6), Todo),
        "regex" => (from(Version::Draft7), Sel("regexp", "Valid")),
        "uint32" => (K8S, Num("uint32")),
        "uint64" => (K8S, Num("uint64")),
        "uri" => (all, Sel("net", "AbsURL")),
        "uri-reference" => (from(Version::Draft6), Sel("net", "URL")),
        _ => return None,
    })
}

pub(crate) fn format(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let Some(name) = d.str_value(n) else { return };
    let lax = !d.cfg.strict_keywords || s.version().is(VersionSet::OPENAPI_LIKE);
    let Some((versions, f)) = format_info(&name) else {
        if !lax {
            d.errf(Some(n), format!("unknown format {}", go_quote(&name)));
        }
        return;
    };
    if !s.version().is(versions) {
        if !lax {
            d.errf(
                Some(n),
                format!(
                    "format {} is not recognized in schema version {}",
                    go_quote(&name),
                    s.version()
                ),
            );
        }
        return;
    }
    match f {
        Fmt::Todo => {}
        Fmt::Sel(pkg, sel) => {
            let x = d.o.pkg_sel(pkg, sel);
            d.add(s, STRING_T, x);
        }
        Fmt::Date => {
            let f = d.o.pkg_sel("time", "Format");
            let a = d.o.string("2006-01-02");
            let c = d.o.call(f, vec![a]);
            d.add(s, STRING_T, c);
        }
        Fmt::Num(t) => {
            let x = d.o.ident(t);
            d.add(s, NUM_T, x);
        }
    }
}
