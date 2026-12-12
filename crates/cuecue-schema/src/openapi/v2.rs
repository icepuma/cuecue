//! Whole `OpenAPI` documents to and from CUE (Go's `ExtractV2` and `GenerateV2`, behind
//! `CUE_EXPERIMENT=openapiv2`).
//!
//! [`extract`] keeps all of a document: every Schema Object becomes CUE under a `#` field at
//! its position, and each `components.schemas` entry becomes a top-level definition.
//! [`generate`] goes the other way.
//!
//! Go unifies the document with the meta-schema `openapimeta.cue`, which marks every Schema
//! Object position. `Meta` is that meta-schema, and `schema_positions` is the
//! unification: it finds the same positions, and fails on the first conflict in document
//! order with the message the evaluator gives.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use cuecue_encoding::{Data, FileId};
use cuecue_format::{Node, NodeId, RelPos};

use crate::generate::{
    CueRef, DescriptionFn, FieldKind, GenerateConfig as JsGenerateConfig, Kind, Literal, NamesFn,
    SchemaValue, default_names_func, generate_many,
};
use crate::jsonschema::builder::Base;
use crate::jsonschema::doc::{self, Doc, V};
use crate::jsonschema::{
    Config as JsConfig, Error, Format, SchemaLoc, Version as JsVersion, extract_tree,
};
use crate::lit::{go_quote, label_needs_quoting, quote, quote_bytes};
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
    extract_document(data, root, name, src, format, cfg).map(|c| (c.text, c.map))
}

/// Like [`extract_with_map`], for document `root` of `data` (a YAML stream has several),
/// as [`cuecue::Converted`] with the number of `//` lines the text starts with that are the
/// file's own comment.
pub fn extract_document(
    data: &Data<'_>,
    root: cuecue_encoding::NodeId,
    name: &str,
    src: &str,
    format: Format,
    cfg: &ExtractConfig,
) -> Result<cuecue::Converted, Error> {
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
    let (text, map) = o.print_with_map(file);
    Ok(cuecue::Converted::new(text, map, o.head_lines(file)))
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

/// Options for [`generate`] (Go's `GenerateConfig`).
#[derive(Default)]
pub struct GenerateConfig {
    /// Names the shared schemas in `components.schemas`; Go's `DefaultNamesFunc` if unset.
    /// With [`GenerateConfig::all_schemas`] it is also given a reference to each top-level
    /// definition.
    pub names_func: Option<Box<NamesFn>>,
    /// The description of a value from its doc comments; the comments if unset.
    pub description_func: Option<Box<DescriptionFn>>,
    /// Put every top-level definition in `components.schemas`, referenced or not.
    pub all_schemas: bool,
    /// Detected from the document's `openapi` field if [`Version::Unknown`].
    pub version: Version,
}

impl std::fmt::Debug for GenerateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenerateConfig")
            .field("all_schemas", &self.all_schemas)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// The document being rebuilt: data as is, generated schemas as CUE text.
enum Gen {
    Struct(Vec<(String, Gen)>),
    List(Vec<Gen>),
    Text(String),
}

/// Generates the `OpenAPI` document `v` (Go's `GenerateV2`), as CUE source of one struct.
///
/// At each Schema Object position a `#` definition is converted to JSON Schema; a position
/// without one is kept as data. Schemas referenced from more than one place go to
/// `components.schemas`, referenced with `$ref`.
///
/// # Errors
///
/// Go's messages: an undetectable version, a value that does not fit the document
/// structure, a `#` beside data, or bad names.
pub fn generate<T: SchemaValue>(v: &T, cfg: GenerateConfig) -> Result<String, String> {
    let version = match cfg.version {
        Version::Unknown => detect_version_value(v)?,
        x => x,
    };
    let js_version = version.jsonschema().map_err(|e| e.to_string())?;
    let mut values = Vec::new();
    collect(v, Some(version.meta()), &mut Vec::new(), &mut values).map_err(|e| {
        if e.starts_with("schema position ") {
            e
        } else {
            format!("value does not conform to the OpenAPI document structure: {e}")
        }
    })?;
    let n_positions = values.len();
    let mut def_paths = Vec::new();
    if cfg.all_schemas {
        for (sel, d) in v.definitions() {
            def_paths.push(CuePath(vec![Selector::Def(sel)]));
            values.push(d);
        }
    }

    // Go wraps the names function so that, with AllSchemas, the top-level schemas are named
    // in the same call as the references: a referenced one arrives as a reference, and a
    // synthetic reference is added for each other one.
    let names = Rc::new(RefCell::new(Names::default()));
    let wrapped = {
        let names = Rc::clone(&names);
        let def_paths = def_paths.clone();
        let names_func = cfg.names_func;
        move |refs: &mut [CueRef]| {
            let mut st = names.borrow_mut();
            st.called = true;
            let is_ref: HashSet<&CuePath> = refs
                .iter()
                .filter(|r| r.inst.is_empty())
                .map(|r| &r.path)
                .collect();
            let synthetic: Vec<CueRef> = def_paths
                .iter()
                .filter(|p| !is_ref.contains(p))
                .map(|p| CueRef {
                    path: p.clone(),
                    ..CueRef::default()
                })
                .collect();
            let n = refs.len();
            let mut all: Vec<CueRef> = refs.iter().cloned().chain(synthetic).collect();
            match &names_func {
                Some(f) => f(&mut all),
                None => default_names_func(&mut all),
            }
            for (r, named) in refs.iter_mut().zip(&all) {
                r.name.clone_from(&named.name);
                if r.inst.is_empty() {
                    st.referenced.insert(r.path.clone(), r.name.clone());
                }
            }
            for r in &all[n..] {
                st.unreferenced.insert(r.path.clone(), r.name.clone());
            }
        }
    };
    let gcfg = JsGenerateConfig {
        version: js_version,
        names_func: Some(Box::new(wrapped)),
        description_func: cfg.description_func,
        ..JsGenerateConfig::default()
    };
    let (exprs, mut shared) = generate_many(&values, SHARED_SCHEMA_ROOT, &gcfg)?;
    // GenerateMany names only when there are references; the top-level schemas always are.
    if !names.borrow().called
        && !def_paths.is_empty()
        && let Some(f) = &gcfg.names_func
    {
        f(&mut []);
    }
    let names = names.borrow();
    for (i, p) in def_paths.iter().enumerate() {
        if names.referenced.contains_key(p) {
            continue;
        }
        let name = names.unreferenced.get(p).cloned().unwrap_or_default();
        if name.is_empty() {
            return Err(format!("NamesFunc did not set a name for {p}"));
        }
        if shared.contains_key(&name) {
            return Err(format!("NamesFunc returned non-unique name {name:?}"));
        }
        shared.insert(name, exprs[n_positions + i].clone());
    }

    let mut generated = exprs.into_iter().take(n_positions);
    let mut doc = build(v, Some(version.meta()), &mut generated)?;
    let Gen::Struct(fields) = &mut doc else {
        return Err("OpenAPI document must be a struct".into());
    };
    merge_components_schemas(fields, shared)?;
    let mut out = String::new();
    write_gen(&mut out, &doc, 0);
    out.push('\n');
    Ok(out)
}

/// The names [`generate`] gave the top-level schemas, by whether they are referenced.
#[derive(Default)]
struct Names {
    called: bool,
    referenced: HashMap<CuePath, String>,
    unreferenced: HashMap<CuePath, String>,
}

/// Go's `sharedSchemaRoot`.
const SHARED_SCHEMA_ROOT: &str = "#/components/schemas";

/// Go's `detectVersion` on an evaluated value.
fn detect_version_value<T: SchemaValue>(v: &T) -> Result<Version, String> {
    let f = v
        .fields()
        .into_iter()
        .find(|f| f.name == "openapi")
        .ok_or("openapi field is required but not found")?;
    match f.value.literal() {
        Some(Literal::String(s)) => Version::detect(&s).map_err(|e| e.to_string()),
        l => {
            let k = f.value.incomplete_kind();
            Err(format!(
                "invalid openapi field (must be string): openapi: cannot use value {} (type {}) as string",
                l.map_or_else(|| doc::kind_name(k.0).to_owned(), |l| lit_text(&l)),
                doc::kind_name(k.0),
            ))
        }
    }
}

/// The regular fields of a struct as Go's `Value.Fields` lists them.
fn data_fields<T: SchemaValue>(v: &T) -> Vec<(String, T)> {
    v.fields()
        .into_iter()
        .filter(|f| f.kind == FieldKind::Regular)
        .map(|f| (f.name, f.value))
        .collect()
}

/// The children of `v` with their labels, and the meta-schema of each.
fn children<T: SchemaValue>(v: &T, m: Option<Meta>) -> Vec<(String, T, Option<Meta>)> {
    let kids: Vec<(String, T)> = if v.incomplete_kind() == Kind::LIST {
        v.list()
            .0
            .into_iter()
            .enumerate()
            .map(|(i, x)| (i.to_string(), x))
            .collect()
    } else if v.incomplete_kind() == Kind::STRUCT {
        data_fields(v)
    } else {
        Vec::new()
    };
    kids.into_iter()
        .map(|(k, x)| {
            let cm = m.and_then(|m| m.child(&k));
            (k, x, cm)
        })
        .collect()
}

/// The `#` definition at a schema position.
fn schema_def<T: SchemaValue>(v: &T) -> Option<T> {
    v.definitions()
        .into_iter()
        .find_map(|(s, d)| (s == "#").then_some(d))
}

/// Go's `collect` after unifying with the meta-schema: the `#` value of every Schema Object
/// position, checking that `v` fits the meta-schema `m` on the way.
fn collect<T: SchemaValue>(
    v: &T,
    m: Option<Meta>,
    path: &mut Vec<String>,
    out: &mut Vec<T>,
) -> Result<(), String> {
    if let Some(m) = m {
        let want = if m.is_list() {
            Kind::LIST
        } else {
            Kind::STRUCT
        };
        let have = v.incomplete_kind();
        if have != want {
            let p = error_path(path);
            let p = if p.is_empty() { p } else { p + ": " };
            let data = v
                .literal()
                .map_or_else(|| doc::kind_name(have.0).to_owned(), |l| lit_text(&l));
            return Err(format!(
                "{p}conflicting values {data} and {} (mismatched types {} and {})",
                m.text(),
                doc::kind_name(have.0),
                doc::kind_name(want.0),
            ));
        }
        if m == Meta::Schema {
            if let Some(sch) = schema_def(v) {
                // A "#" beside data would be converted while the data is dropped.
                if let Some((name, _)) = data_fields(v).into_iter().next() {
                    let at = CuePath(path.iter().map(|s| Selector::Str(s.clone())).collect());
                    return Err(format!(
                        "schema position {at} has both a # definition and a data field {name:?}; a # schema cannot be combined with data"
                    ));
                }
                out.push(sch);
            }
            return Ok(());
        }
    }
    for (k, x, cm) in children(v, m) {
        path.push(k);
        let r = collect(&x, cm, path, out);
        path.pop();
        r?;
    }
    Ok(())
}

/// Go's `build`: the document with the generated schemas in place of the `#` positions, in
/// the order [`collect`] found them.
fn build<T: SchemaValue>(
    v: &T,
    m: Option<Meta>,
    generated: &mut impl Iterator<Item = String>,
) -> Result<Gen, String> {
    if m == Some(Meta::Schema) && schema_def(v).is_some() {
        return Ok(Gen::Text(generated.next().unwrap_or_default()));
    }
    let k = v.incomplete_kind();
    if k == Kind::STRUCT || k == Kind::LIST {
        let mut elts = Vec::new();
        for (label, x, cm) in children(v, m) {
            elts.push((label, build(&x, cm, generated)?));
        }
        return Ok(if k == Kind::LIST {
            Gen::List(elts.into_iter().map(|(_, g)| g).collect())
        } else {
            Gen::Struct(elts)
        });
    }
    v.literal()
        .map(|l| Gen::Text(lit_text(&l)))
        .ok_or_else(|| format!("cannot represent value at {} as an expression", v.path()))
}

/// Go's `mergeComponentsSchemas`.
fn merge_components_schemas(
    doc: &mut Vec<(String, Gen)>,
    shared: std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    if shared.is_empty() {
        return Ok(());
    }
    let components = find_or_add_struct(doc, "components");
    let schemas = find_or_add_struct(components, "schemas");
    for (name, e) in shared {
        if schemas.iter().any(|(l, _)| *l == name) {
            return Err(format!(
                "generated schema {name:?} conflicts with an existing components.schemas entry"
            ));
        }
        schemas.push((name, Gen::Text(e)));
    }
    Ok(())
}

/// Go's `findOrAddStruct`.
fn find_or_add_struct<'a>(
    st: &'a mut Vec<(String, Gen)>,
    name: &str,
) -> &'a mut Vec<(String, Gen)> {
    let i = st
        .iter()
        .position(|(l, g)| l == name && matches!(g, Gen::Struct(_)));
    let i = i.unwrap_or_else(|| {
        st.push((name.to_owned(), Gen::Struct(Vec::new())));
        st.len() - 1
    });
    match &mut st[i].1 {
        Gen::Struct(f) => f,
        _ => unreachable!("found or added a struct"),
    }
}

fn write_gen(out: &mut String, g: &Gen, depth: usize) {
    let indent = "\t".repeat(depth + 1);
    match g {
        Gen::Text(t) => out.push_str(t),
        Gen::List(es) => {
            out.push('[');
            for (i, e) in es.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_gen(out, e, depth);
            }
            out.push(']');
        }
        Gen::Struct(fs) => {
            out.push('{');
            for (l, e) in fs {
                out.push('\n');
                out.push_str(&indent);
                out.push_str(&quote(l));
                out.push_str(": ");
                write_gen(out, e, depth + 1);
            }
            if !fs.is_empty() {
                out.push('\n');
                out.push_str(&"\t".repeat(depth));
            }
            out.push('}');
        }
    }
}

/// CUE syntax of a concrete value.
fn lit_text(l: &Literal) -> String {
    match l {
        Literal::Null => "null".into(),
        Literal::Bool(b) => b.to_string(),
        Literal::Int(s) | Literal::Float(s) => s.clone(),
        Literal::String(s) => quote(s),
        Literal::Bytes(b) => quote_bytes(b, 0),
        Literal::List(es) => format!(
            "[{}]",
            es.iter().map(lit_text).collect::<Vec<_>>().join(", ")
        ),
        Literal::Struct(fs) => format!(
            "{{{}}}",
            fs.iter()
                .map(|(k, v)| format!("{}: {}", quote(k), lit_text(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}
