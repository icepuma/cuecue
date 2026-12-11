//! Whole `OpenAPI` documents to CUE (Go's `ExtractV2`, behind `CUE_EXPERIMENT=openapiv2`).
//!
//! [`extract`] keeps all of a document: every Schema Object becomes CUE under a `#` field at
//! its position, and each `components.schemas` entry becomes a top-level definition.
//! Go's `GenerateV2` goes the other way; it is not ported yet.
//!
//! Go unifies the document with the meta-schema `openapimeta.cue`, which marks every Schema
//! Object position. `Meta` is that meta-schema, and `schema_positions` is the
//! unification: it finds the same positions, and fails on the first conflict in document
//! order with the message the evaluator gives.

use std::collections::HashSet;

use cuecue_encoding::{Data, FileId};
use cuecue_format::{Node, NodeId, RelPos};

use crate::jsonschema::builder::Base;
use crate::jsonschema::doc::{self, Doc, V};
use crate::jsonschema::{
    Config as JsConfig, Error, Format, SchemaLoc, Version as JsVersion, extract_tree,
};
use crate::lit::{go_quote, label_needs_quoting, quote};
use crate::path::{CuePath, Selector, pointer_from_tokens};

/// The `OpenAPI` version of a document (Go's `openapi.Version`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Version {
    /// Detected from the document's `openapi` field.
    #[default]
    Unknown,
    V3_0,
    V3_1,
    /// A Kubernetes CRD, treated as `OpenAPI` 3.0 for now (as Go does).
    KubernetesCrd,
}

impl Version {
    /// Go's `jsonschemaVersion`: the JSON Schema dialect of the document's schemas.
    fn jsonschema(self) -> Result<JsVersion, Error> {
        match self {
            Version::V3_0 | Version::KubernetesCrd => Ok(JsVersion::OpenApi),
            Version::V3_1 => Ok(JsVersion::Draft2020_12),
            Version::Unknown => Err(Error::msg("unsupported OpenAPI version 0")),
        }
    }

    /// Go's `metaSchema`.
    fn meta(self) -> Meta {
        Meta::Document(self == Version::V3_1)
    }

    /// Go's `detectVersion` on the value of the `openapi` field (`Err` with Go's message).
    fn detect(s: &str) -> Result<Version, Error> {
        // The patch version is disregarded, as the specification says.
        if s.starts_with("3.0.") {
            Ok(Version::V3_0)
        } else if s.starts_with("3.1.") {
            Ok(Version::V3_1)
        } else {
            Err(Error::msg(format!(
                "unknown OpenAPI version {}",
                go_quote(s)
            )))
        }
    }
}

/// Options for [`extract`] (Go's `openapi.ExtractConfig`).
#[derive(Debug, Default, Clone)]
pub struct ExtractConfig {
    /// Adds a `package` clause.
    pub pkg_name: String,
    /// [`Version::Unknown`] detects it from the `openapi` field.
    pub version: Version,
    /// Report unsupported features instead of ignoring them.
    pub strict_features: bool,
    /// Report unknown keywords (always on for `OpenAPI` 3.0).
    pub strict_keywords: bool,
}

/// A type of `openapimeta.cue`: what is expected at a position of the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Meta {
    /// `#Document_3_0`, or `#Document_3_1` if set.
    Document(bool),
    /// `#Components_3_0`, or `#Components_3_1` if set.
    Components(bool),
    /// `#SchemaObject`.
    Schema,
    PathItem,
    Operation,
    /// `#Parameter` and `#Header`, which have the same shape.
    Parameter,
    MediaType,
    RequestBody,
    Response,
    /// `#Content`: `[string]: #MediaType`.
    Content,
    /// `[string]: #PathItem`, also `#Callback`.
    PathItems,
    /// `[string]: #Callback`.
    Callbacks,
    /// `[string]: X` for the other X.
    Map(Elem),
    /// `[...#Parameter]`.
    Parameters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Elem {
    Schema,
    Response,
    Parameter,
    Header,
    RequestBody,
}

impl Meta {
    /// The type of field `key` (an index for lists), if the meta-schema has one: the rest is
    /// left open by `...`.
    fn child(self, key: &str) -> Option<Meta> {
        Some(match self {
            Meta::Document(v31) => match key {
                "paths" => Meta::PathItems,
                "webhooks" if v31 => Meta::PathItems,
                "components" => Meta::Components(v31),
                _ => return None,
            },
            Meta::Components(v31) => match key {
                "schemas" => Meta::Map(Elem::Schema),
                "responses" => Meta::Map(Elem::Response),
                "parameters" => Meta::Map(Elem::Parameter),
                "requestBodies" => Meta::Map(Elem::RequestBody),
                "headers" => Meta::Map(Elem::Header),
                "pathItems" if v31 => Meta::PathItems,
                _ => return None,
            },
            Meta::Schema => return None,
            Meta::PathItem => match key {
                "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace" => {
                    Meta::Operation
                }
                "parameters" => Meta::Parameters,
                _ => return None,
            },
            Meta::Operation => match key {
                "parameters" => Meta::Parameters,
                "requestBody" => Meta::RequestBody,
                "responses" => Meta::Map(Elem::Response),
                "callbacks" => Meta::Callbacks,
                _ => return None,
            },
            Meta::Parameter => match key {
                "schema" => Meta::Schema,
                "content" => Meta::Content,
                _ => return None,
            },
            Meta::MediaType => match key {
                "schema" => Meta::Schema,
                _ => return None,
            },
            Meta::RequestBody => match key {
                "content" => Meta::Content,
                _ => return None,
            },
            Meta::Response => match key {
                "content" => Meta::Content,
                "headers" => Meta::Map(Elem::Header),
                _ => return None,
            },
            Meta::Content => Meta::MediaType,
            Meta::PathItems => Meta::PathItem,
            Meta::Callbacks => Meta::PathItems,
            Meta::Map(e) => match e {
                Elem::Schema => Meta::Schema,
                Elem::Response => Meta::Response,
                Elem::Parameter | Elem::Header => Meta::Parameter,
                Elem::RequestBody => Meta::RequestBody,
            },
            Meta::Parameters => Meta::Parameter,
        })
    }

    /// The meta-schema's value here as the evaluator prints it in a conflict.
    fn text(self) -> &'static str {
        match self {
            Meta::Document(_) => "{paths?:{[string]:#PathItem},components?:#Components_3_0,...}",
            // #Components_3_1 embeds #Components_3_0, which the conflict names.
            Meta::Components(_) => {
                "{schemas?:{[string]:#SchemaObject},responses?:{[string]:#Response},parameters?:{[string]:#Parameter},requestBodies?:{[string]:#RequestBody},headers?:{[string]:#Header},...}"
            }
            Meta::Schema => "{_openapiSchema:true,...}",
            Meta::PathItem => {
                "{get?:#Operation,put?:#Operation,post?:#Operation,delete?:#Operation,options?:#Operation,head?:#Operation,patch?:#Operation,trace?:#Operation,parameters?:[...#Parameter],...}"
            }
            Meta::Operation => {
                "{parameters?:[...#Parameter],requestBody?:#RequestBody,responses?:{[string]:#Response},callbacks?:{[string]:#Callback},...}"
            }
            Meta::Parameter => "{schema?:#SchemaObject,content?:#Content,...}",
            Meta::MediaType => "{schema?:#SchemaObject,...}",
            Meta::RequestBody => "{content?:#Content,...}",
            Meta::Response => "{content?:#Content,headers?:{[string]:#Header},...}",
            Meta::Content => "{[string]:#MediaType}",
            Meta::PathItems => "{[string]:#PathItem}",
            Meta::Callbacks => "{[string]:#Callback}",
            Meta::Map(Elem::Schema) => "{[string]:#SchemaObject}",
            Meta::Map(Elem::Response) => "{[string]:#Response}",
            Meta::Map(Elem::Parameter) => "{[string]:#Parameter}",
            Meta::Map(Elem::Header) => "{[string]:#Header}",
            Meta::Map(Elem::RequestBody) => "{[string]:#RequestBody}",
            Meta::Parameters => "[...#Parameter]",
        }
    }

    fn is_list(self) -> bool {
        self == Meta::Parameters
    }
}

/// Go's evaluator path of an error: labels joined by `.`, quoted where needed.
fn error_path(path: &[String]) -> String {
    path.iter()
        .map(|s| {
            if s.parse::<usize>().is_ok() || !label_needs_quoting(s) {
                s.clone()
            } else {
                quote(s)
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// A data value as the evaluator prints it in a conflict (compact CUE).
fn compact(doc: &Doc<'_, '_>, v: V) -> String {
    match doc.kind(v) {
        doc::STRUCT => {
            let fields: Vec<String> = doc
                .fields(v)
                .into_iter()
                .map(|(k, x)| {
                    let k = if label_needs_quoting(k) {
                        quote(k)
                    } else {
                        k.to_owned()
                    };
                    format!("{k}:{}", compact(doc, x))
                })
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        doc::LIST => {
            let items: Vec<String> = doc.items(v).into_iter().map(|x| compact(doc, x)).collect();
            format!("[{}]", items.join(","))
        }
        _ => doc.literal(v),
    }
}

/// Unifies the document with the meta-schema: the Schema Object positions, in document order,
/// or the first conflict.
fn schema_positions(doc: &Doc<'_, '_>, root: V, meta: Meta) -> Result<Vec<V>, Error> {
    fn walk(
        doc: &Doc<'_, '_>,
        v: V,
        m: Meta,
        path: &mut Vec<String>,
        out: &mut Vec<V>,
    ) -> Result<(), String> {
        let want = if m.is_list() { doc::LIST } else { doc::STRUCT };
        let have = doc.kind(v);
        if have != want {
            let p = error_path(path);
            let p = if p.is_empty() { p } else { p + ": " };
            return Err(format!(
                "{p}conflicting values {} and {} (mismatched types {} and {})",
                compact(doc, v),
                m.text(),
                doc::kind_name(have),
                doc::kind_name(want),
            ));
        }
        if m == Meta::Schema {
            out.push(v);
            return Ok(());
        }
        let children: Vec<(String, V)> = if m.is_list() {
            doc.items(v)
                .into_iter()
                .enumerate()
                .map(|(i, x)| (i.to_string(), x))
                .collect()
        } else {
            doc.fields(v)
                .into_iter()
                .map(|(k, x)| (k.to_owned(), x))
                .collect()
        };
        for (k, x) in children {
            let Some(cm) = m.child(&k) else { continue };
            path.push(k);
            let r = walk(doc, x, cm, path, out);
            path.pop();
            r?;
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(doc, root, meta, &mut Vec::new(), &mut out).map_err(|e| {
        Error::msg(format!(
            "value does not conform to the OpenAPI document structure: {e}"
        ))
    })?;
    Ok(out)
}

/// Go's `detectVersion` on a document.
fn detect_version(doc: &Doc<'_, '_>, root: V) -> Result<Version, Error> {
    let v = doc
        .lookup(root, "openapi")
        .ok_or_else(|| Error::msg("openapi field is required but not found"))?;
    let s = doc.as_str(v).ok_or_else(|| {
        Error::msg(format!(
            "invalid openapi field (must be string): openapi: cannot use value {} (type {}) as string",
            doc.literal(v),
            doc::kind_name(doc.kind(v)),
        ))
    })?;
    Version::detect(s)
}

/// The JSON Pointer tokens of `v` below the document root.
fn tokens(doc: &Doc<'_, '_>, v: V, root: V) -> Vec<String> {
    doc.rel_path(v, root)
        .0
        .iter()
        .map(Selector::unquoted)
        .collect()
}

/// Go's `mapRefV2`: `components.schemas` entries become top-level definitions (`#Name`, or
/// `#."some-name"` when the name is no identifier); any other schema goes to the `#` field at
/// its own position, which the base holds.
fn map_ref(loc: &SchemaLoc) -> Result<(String, CuePath), String> {
    if !loc.is_local {
        return Err(format!(
            "external schema reference {} is not supported",
            loc.id
        ));
    }
    let sels = &loc.path.0;
    if let [Selector::Str(c), Selector::Str(s), name] = &sels[..]
        && c == "components"
        && s == "schemas"
    {
        let name = name.unquoted();
        if !label_needs_quoting(&name) {
            return Ok((
                String::new(),
                CuePath(vec![Selector::Def(format!("#{name}"))]),
            ));
        }
        return Ok((
            String::new(),
            CuePath(vec![Selector::Def("#".into()), Selector::Str(name)]),
        ));
    }
    let mut sels = sels.clone();
    sels.push(Selector::Def("#".into()));
    Ok((String::new(), CuePath(sels)))
}

/// Go's `buildBase`: the document without `components.schemas`, with a `_` placeholder at each
/// schema position for the extraction to fill.
fn build_base(
    doc: &Doc<'_, '_>,
    root: V,
    schemas: &HashSet<V>,
) -> Result<Vec<(String, Base)>, Error> {
    /// `None`: skip the value.
    fn expr(doc: &Doc<'_, '_>, v: V, path: &mut Vec<String>, schemas: &HashSet<V>) -> Option<Base> {
        // Go's isUnderComponentsSchemas.
        if path.len() >= 2 && path[0] == "components" && path[1] == "schemas" {
            return None;
        }
        if schemas.contains(&v) {
            return Some(Base::Hole);
        }
        match doc.kind(v) {
            doc::STRUCT => {
                let fields = doc.fields(v);
                let had_fields = !fields.is_empty();
                let mut elts = Vec::new();
                for (k, x) in fields {
                    path.push(k.to_owned());
                    let e = expr(doc, x, path, schemas);
                    path.pop();
                    if let Some(e) = e {
                        elts.push((k.to_owned(), e));
                    }
                }
                // Skip a struct whose every field was skipped (a components section that
                // held only schemas), but keep one that was empty to begin with.
                if had_fields && elts.is_empty() {
                    return None;
                }
                Some(Base::Struct(elts))
            }
            doc::LIST => {
                let mut elts = Vec::new();
                for (i, x) in doc.items(v).into_iter().enumerate() {
                    path.push(i.to_string());
                    // List elements are never below components.schemas.
                    let e = expr(doc, x, path, schemas);
                    path.pop();
                    elts.push(e.unwrap_or(Base::Hole));
                }
                Some(Base::List(elts))
            }
            _ => Some(Base::Leaf(v)),
        }
    }
    match expr(doc, root, &mut Vec::new(), schemas) {
        Some(Base::Struct(elts)) => Ok(elts),
        // A document without fields other than component schemas.
        None => Ok(Vec::new()),
        Some(_) => Err(Error::msg("OpenAPI document must be a struct")),
    }
}

/// Converts the `OpenAPI` document in the first document of `data` (decoded from `src`, a file
/// named `name`) to CUE source.
pub fn extract(
    data: &Data<'_>,
    name: &str,
    src: &str,
    format: Format,
    cfg: &ExtractConfig,
) -> Result<String, Error> {
    extract_with_map(data, name, src, format, cfg).map(|(s, _)| s)
}

/// Like [`extract`], plus a map from the CUE text back to `src` (see
/// [`crate::jsonschema::extract_with_map`]).
pub fn extract_with_map(
    data: &Data<'_>,
    name: &str,
    src: &str,
    format: Format,
    cfg: &ExtractConfig,
) -> Result<(String, Vec<(u32, u32)>), Error> {
    let root = data.root().ok_or_else(|| Error::msg("empty input"))?.id();
    extract_document(data, root, name, src, format, cfg)
}

/// Like [`extract_with_map`], for document `root` of `data` (a YAML stream has several).
pub fn extract_document(
    data: &Data<'_>,
    root: cuecue_encoding::NodeId,
    name: &str,
    src: &str,
    format: Format,
    cfg: &ExtractConfig,
) -> Result<(String, Vec<(u32, u32)>), Error> {
    let doc = Doc::new(data, root, name, src, format);
    let r = doc.root();
    let version = match cfg.version {
        Version::Unknown => detect_version(&doc, r)?,
        v => v,
    };
    let js_version = version.jsonschema()?;
    let positions = schema_positions(&doc, r, version.meta())?;

    // All schemas are extracted in one go, so that references between them resolve to shared
    // definitions rather than being duplicated.
    let roots = positions
        .iter()
        .map(|&v| {
            let toks = tokens(&doc, v, r);
            format!("#{}", pointer_from_tokens(toks.iter().map(String::as_str)))
        })
        .collect();
    let schemas: HashSet<V> = positions.into_iter().collect();
    let base = build_base(&doc, r, &schemas)?;
    let js = JsConfig {
        pkg_name: cfg.pkg_name.clone(),
        roots: Some(roots),
        map_ref: Some(Box::new(map_ref)),
        base: Some(base),
        default_version: js_version,
        strict_features: cfg.strict_features,
        strict_keywords: js_version == JsVersion::OpenApi || cfg.strict_keywords,
        allow_non_existent_root: true,
        ..JsConfig::default()
    };
    let (mut o, file) = extract_tree(&doc, r, &js, |_, _| Vec::new())?;
    arrange_decls(&mut o, file);
    Ok(o.print_with_map(file))
}

/// Go's `arrangeDecls`: `openapi` and `info` first, then the definitions, then the rest of
/// the document.
fn arrange_decls(o: &mut crate::out::Out, file: NodeId) {
    let decls = match o.node(file) {
        Node::File { decls } => decls.clone(),
        _ => return,
    };
    // Go's File.Preamble: the package clause, imports and what precedes them.
    let mut p = 0;
    for (i, &d) in decls.iter().enumerate() {
        match o.node(d) {
            Node::Package { .. } | Node::ImportDecl { .. } => p = i + 1,
            Node::CommentGroup { .. } | Node::Attribute { .. } => {}
            _ => break,
        }
    }
    let (mut head, mut defs, mut tail) = (Vec::new(), Vec::new(), Vec::new());
    for &d in &decls[p..] {
        let Node::Field(f) = o.node(d) else {
            defs.push(d);
            continue;
        };
        let name = f.label.and_then(|l| o.label_name(l)).unwrap_or_default();
        match name.as_str() {
            "openapi" | "info" => head.push(d),
            n if n.is_empty() || n.starts_with('#') => defs.push(d),
            _ => tail.push(d),
        }
    }
    for group in [&head, &tail] {
        for (i, &d) in group.iter().enumerate() {
            o.set_rel(
                d,
                if i == 0 {
                    RelPos::NewSection
                } else {
                    RelPos::Newline
                },
            );
        }
    }
    // The definitions keep the new-section positioning they were built with.
    let mut out = decls[..p].to_vec();
    out.extend(head);
    out.extend(defs);
    out.extend(tail);
    if let Node::File { decls } = o.node_mut(file) {
        *decls = out;
    }
}

/// Like [`extract`], decoding `src` as JSON or, for `.yaml`/`.yml` names, YAML.
pub fn extract_str(name: &str, src: &str, cfg: &ExtractConfig) -> Result<String, Error> {
    let format = Format::from_name(name);
    let data = format
        .decode(src, FileId(0))
        .map_err(|e| Error::msg(e.to_string()))?;
    extract(&data, name, src, format, cfg)
}
