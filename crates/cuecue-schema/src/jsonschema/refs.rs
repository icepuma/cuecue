//! `$ref`, `$id` and schema location mapping (Go's `ref.go` and `constraintRef`).

use std::collections::HashSet;

use super::combinator::type_kinds;
use super::decode::{ALL_TYPES, Decoder, State};
use super::doc::{BOOL, Doc, Kinds, LIST, NULL, STRING, STRUCT, V};
use super::{DEFAULT_ROOT_ID_HOST, MapFn, SchemaLoc, Version, VersionSet};
use crate::lit::{is_valid_ident, label_needs_quoting};
use crate::path::{CuePath, Selector, pointer_from_path, pointer_from_tokens, pointer_tokens};
use crate::url::Url;

/// Go's `parseRootRef`.
pub(crate) fn parse_root_ref(s: &str) -> Result<CuePath, String> {
    let u = Url::parse(s).map_err(|e| format!("invalid JSON reference: {e}"))?;
    if !u.host.is_empty() || !u.path.is_empty() || !u.opaque.is_empty() {
        return Err(format!("external references ({s}) not supported in Root"));
    }
    let frag = u.fragment.strip_suffix('/').unwrap_or(&u.fragment);
    Ok(CuePath(
        pointer_tokens(frag)
            .into_iter()
            .map(|t| match t.parse::<u64>() {
                Ok(i) if i.to_string() == t => {
                    Selector::Index(usize::try_from(i).unwrap_or(usize::MAX))
                }
                _ => Selector::Str(t),
            })
            .collect(),
    ))
}

/// Looks up a path of string and index selectors below `v`.
pub(crate) fn lookup_cue_path(doc: &Doc<'_, '_>, mut v: V, p: &CuePath) -> Option<V> {
    for s in p.selectors() {
        v = match s {
            Selector::Str(k) if doc.kind(v) == STRUCT => doc.lookup(v, k)?,
            Selector::Index(i) if doc.kind(v) == LIST => doc.item(v, *i)?,
            _ => return None,
        };
    }
    Some(v)
}

/// Go's `lookupRoot`.
pub(crate) fn lookup_root(doc: &Doc<'_, '_>, v: V, s: &str) -> Result<Option<V>, String> {
    let u = Url::parse(s).map_err(|e| format!("invalid JSON reference: {e}"))?;
    if !u.host.is_empty() || !u.path.is_empty() || !u.opaque.is_empty() {
        return Err(format!("external references ({s}) not supported in Roots"));
    }
    let frag = u.fragment.strip_suffix('/').unwrap_or(&u.fragment);
    Ok(lookup_json_pointer(doc, v, frag))
}

/// Go's `lookupJSONPointer`; `None` when there is no such value.
pub(crate) fn lookup_json_pointer(doc: &Doc<'_, '_>, mut v: V, p: &str) -> Option<V> {
    for part in pointer_tokens(p) {
        v = match doc.kind(v) {
            STRUCT => doc.lookup(v, &part)?,
            LIST => {
                if part.len() > 1 && part.starts_with('0') {
                    return None;
                }
                let i: usize = part.parse().ok()?;
                doc.item(v, i)?
            }
            _ => return None,
        };
    }
    Some(v)
}

fn same_schema_root(a: &Url, b: &Url) -> bool {
    a.host == b.host && a.path == b.path && a.opaque == b.opaque
}

/// Go's `resolveURI`.
pub(crate) fn resolve_uri(d: &mut Decoder<'_, '_, '_>, s: &State, n: V) -> Option<Url> {
    let str = d.str_value(n)?;
    let u = match Url::parse(&str) {
        Ok(u) => u,
        Err(e) => {
            d.errf(Some(n), format!("invalid JSON reference: {e}"));
            return None;
        }
    };
    if u.is_abs() {
        if u.host == DEFAULT_ROOT_ID_HOST {
            d.errf(
                Some(n),
                format!("invalid use of default root ID host ({DEFAULT_ROOT_ID_HOST}) in URI"),
            );
            return None;
        }
        return Some(u);
    }
    let sr = d.schema_root(s);
    Some(d.frame_id(sr).resolve(&u))
}

/// Go's `constraintRef`.
pub(crate) fn constraint_ref(d: &mut Decoder<'_, '_, '_>, _key: &str, n: V, s: &mut State) {
    let Some(u) = resolve_uri(d, s, n) else {
        return;
    };
    let sr = d.schema_root(s);
    let sr_id = d.frame_id(sr);
    if u.fragment.is_empty() && d.frames[sr].is_root && same_schema_root(&u, &sr_id) {
        if let Some(e) = d.ref_expr(n, "", &CuePath::default()) {
            d.add_all(s, e);
        }
        return;
    }
    let (import_path, path) = match cue_location_for_ref(d, n, &u, sr) {
        Ok(x) => x,
        Err(e) => {
            d.errf(Some(n), e);
            return;
        }
    };
    if let Some(e) = d.ref_expr(n, &import_path, &path) {
        d.add_all(s, e);
        let types = ref_types(d, sr, n);
        s.info.allowed_types &= types;
        s.info.known_types &= types;
    }
}

fn cue_location_for_ref(
    d: &mut Decoder<'_, '_, '_>,
    _n: V,
    u: &Url,
    sr: usize,
) -> Result<(String, CuePath), String> {
    if let Some(&ds) = d.defs.get(&u.to_string()) {
        let ds = &d.def_store[ds];
        return Ok((ds.import_path.clone(), ds.path.clone()));
    }
    let mut loc = SchemaLoc {
        id: u.clone(),
        is_local: false,
        path: CuePath::default(),
    };
    let is_anchor = !u.fragment.is_empty() && !u.fragment.starts_with('/');
    if !is_anchor {
        let sr_id = d.frame_id(sr);
        let has_base = same_schema_root(u, &d.root_id) || same_schema_root(u, &sr_id);
        if has_base {
            let Some(target) = lookup_json_pointer(d.doc, d.frames[sr].pos, &u.fragment) else {
                return Err("reference to non-existent schema".into());
            };
            if let Some(Some(ds)) = d.def_for_value.get(&target) {
                let ds = &d.def_store[*ds];
                return Ok((ds.import_path.clone(), ds.path.clone()));
            }
            d.ensure_definition(target);
            loc.is_local = true;
            loc.path = d.doc.rel_path(target, d.root);
        }
    }
    d.map_ref(&loc)
        .map_err(|e| format!("cannot determine CUE location for JSON Schema location {loc}: {e}"))
}

/// Go's `hasOwnID`, for the schema root frame `root`.
fn has_own_id(d: &Decoder<'_, '_, '_>, root: usize, v: V) -> bool {
    let is_id = |k: &str| d.doc.lookup(v, k).is_some_and(|x| d.doc.kind(x) == STRING);
    is_id("$id") || (d.frames[root].version.is(VersionSet::to(Version::Draft4)) && is_id("id"))
}

/// Go's `localRefTarget`, resolving against the schema root frame `root`.
pub(crate) fn local_ref_target(d: &Decoder<'_, '_, '_>, root: usize, n: V) -> Option<V> {
    let s = d.doc.as_str(n)?;
    let u = Url::parse(s).ok()?;
    let id = d.frame_id(root);
    let u = id.resolve(&u);
    if !same_schema_root(&u, &id) || (!u.fragment.is_empty() && !u.fragment.starts_with('/')) {
        return None;
    }
    let pos = d.frames[root].pos;
    let target = lookup_json_pointer(d.doc, pos, &u.fragment)?;
    let sels = d.doc.rel_path(target, pos).0;
    let mut v = pos;
    for sel in &sels[..sels.len().saturating_sub(1)] {
        v = match sel {
            Selector::Str(k) => d.doc.lookup(v, k)?,
            Selector::Index(i) => d.doc.item(v, *i)?,
            _ => return None,
        };
        if has_own_id(d, root, v) {
            return None;
        }
    }
    Some(target)
}

/// Go's `refTypes`.
fn ref_types(d: &Decoder<'_, '_, '_>, root: usize, mut n: V) -> Kinds {
    let mut seen: HashSet<V> = HashSet::new();
    loop {
        let Some(target) = local_ref_target(d, root, n) else {
            return ALL_TYPES;
        };
        if d.doc.kind(target) != STRUCT || seen.contains(&target) {
            return ALL_TYPES;
        }
        if let Some(r) = d.doc.lookup(target, "$ref") {
            if has_own_id(d, root, target) {
                return ALL_TYPES;
            }
            seen.insert(target);
            n = r;
            continue;
        }
        let Some(typ) = d.doc.lookup(target, "type") else {
            return ALL_TYPES;
        };
        let mut types = type_kinds(d, typ);
        if let Some(nl) = d.doc.lookup(target, "nullable")
            && d.doc.kind(nl) == BOOL
            && d.doc.as_bool(nl) == Some(true)
        {
            types |= NULL;
        }
        return types;
    }
}

/// Go's `defaultMapRef` with the given `Map` (or Go's `defaultMap`) and `DefaultMapURL`.
pub(crate) fn default_map_ref(
    loc: &SchemaLoc,
    map: Option<MapFn>,
) -> Result<(String, CuePath), String> {
    let (import_path, base, fragment) = if loc.is_local {
        (
            String::new(),
            CuePath::default(),
            pointer_from_path(&loc.path),
        )
    } else {
        let u = loc.id.with_fragment("");
        let (ip, p) = default_map_url(&u);
        (ip, p, loc.id.fragment.clone())
    };
    if !fragment.is_empty() && !fragment.starts_with('/') {
        return Err(format!("anchors ({fragment}) not supported"));
    }
    let parts = pointer_tokens(&fragment);
    let sels = match map {
        Some(f) => f(&parts)?,
        None => default_map(&parts),
    };
    Ok((import_path, base.concat(&CuePath(sels))))
}

/// Go's `defaultMap`.
fn default_map(a: &[String]) -> Vec<Selector> {
    if a.is_empty() {
        return Vec::new();
    }
    if a.len() != 2 || (a[0] != "definitions" && a[0] != "$defs") {
        let p = pointer_from_tokens(a.iter().map(String::as_str));
        return vec![Selector::HiddenDef("_#defs".into()), Selector::Str(p)];
    }
    let name = &a[1];
    if !name.is_empty() && !label_needs_quoting(name) {
        return vec![Selector::Def(format!("#{name}"))];
    }
    vec![Selector::Def("#".into()), Selector::Str(name.clone())]
}

/// Go's `DefaultMapURL`.
fn default_map_url(u: &Url) -> (String, CuePath) {
    let mut p = u.path.clone();
    let mut base = path_base(&p);
    if !is_valid_ident(&base) {
        base = base.strip_suffix(".json").unwrap_or(&base).to_owned();
        if !is_valid_ident(&base) {
            base = "schema".into();
        }
        p.push(':');
        p.push_str(&base);
    }
    if !u.opaque.is_empty() {
        return (base64_raw_url(u.opaque.as_bytes()), CuePath::default());
    }
    (format!("{}{p}", u.host), CuePath::default())
}

fn path_base(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let p = p.trim_end_matches('/');
    let p = p.rsplit('/').next().unwrap_or(p);
    if p.is_empty() {
        "/".into()
    } else {
        p.to_owned()
    }
}

fn base64_raw_url(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &x)| n | u32::from(x) << (16 - 8 * i));
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Go's `ast.ParseImportPath(p).Qualifier`.
pub(crate) fn import_qualifier(p: &str) -> String {
    if let Some(i) = p.rfind(['/', ':'])
        && p.as_bytes()[i] == b':'
    {
        return p[i + 1..].to_owned();
    }
    let path = p
        .split_once('@')
        .filter(|(_, v)| !v.is_empty())
        .map_or(p, |(a, _)| a);
    let q = path.rsplit('/').next().unwrap_or(path);
    if !is_valid_ident(q) || q.starts_with('#') || q == "_" {
        return String::new();
    }
    q.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(
            import_qualifier("acme.com/external-foo.json:schema"),
            "schema"
        );
        assert_eq!(import_qualifier("strings"), "strings");
        assert_eq!(import_qualifier("acme.com/a-b"), "");
        assert_eq!(base64_raw_url(b"uuid:deadbeef"), "dXVpZDpkZWFkYmVlZg");
        assert_eq!(path_base("/a/b.json"), "b.json");
    }
}
