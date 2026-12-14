//! `OpenAPI` 3 to CUE (Go's `encoding/openapi.Extract`): the schemas in `components.schemas`
//! become definitions, `info` is kept with defaults for `title` and `version`. [`generate`]
//! goes the other way.

mod build;
pub mod v2;

mod builtin;

pub use build::{GenConfig, GenError, generate, generate_compact};
pub use builtin::package;

use cuecue_encoding::{Data, FileId};
use cuecue_format::{Constraint, Node, NodeId, RelPos};
use cuecue_syntax::lexer::TokenKind as T;

use crate::jsonschema::doc::{self, Doc, V};
use crate::jsonschema::{Config as JsConfig, Error, Format, Version, extract_tree};
use crate::lit::{go_quote, label_needs_quoting};
use crate::out::Out;
use crate::path::Selector;

/// Options for [`extract`] (Go's `openapi.Config`, as far as extraction uses it).
#[derive(Debug, Default, Clone)]
pub struct Config {
    /// Adds a `package` clause, carrying the title and description as its doc comment.
    pub pkg_name: String,
    /// Report unsupported features instead of ignoring them.
    pub strict_features: bool,
    /// Report unknown keywords (always on for `OpenAPI` 3.0).
    pub strict_keywords: bool,
}

/// Converts the `OpenAPI` document in the first document of `data` (decoded from `src`, a file
/// named `name`) to CUE source.
pub fn extract(
    data: &Data<'_>,
    name: &str,
    src: &str,
    format: Format,
    cfg: &Config,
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
    cfg: &Config,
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
    cfg: &Config,
) -> Result<cuecue::Converted, Error> {
    let doc = Doc::new(data, root, name, src, format);
    let r = doc.root();
    let version = doc
        .lookup(r, "openapi")
        .ok_or_else(|| Error::msg("openapi field is required but not found"))?;
    let version = doc.as_str(version).ok_or_else(|| {
        Error::msg(format!(
            "invalid openapi field (must be string): openapi: cannot use value {} (type {}) as string",
            doc.literal(version),
            doc::kind_name(doc.kind(version)),
        ))
    })?;
    let schema_version = if version.starts_with("3.0.") {
        Version::OpenApi
    } else if version.starts_with("3.1.") {
        Version::Draft2020_12
    } else {
        return Err(Error::msg(format!(
            "unknown OpenAPI version {}",
            go_quote(version)
        )));
    };
    let info = doc.lookup(r, "info");
    let info_str = |k: &str| {
        info.and_then(|i| doc.lookup(i, k))
            .and_then(|v| doc.as_str(v))
            .unwrap_or("")
    };
    let mut comment = info_str("title").to_owned();
    let description = info_str("description");
    if !description.is_empty() {
        comment.push_str("\n\n");
        comment.push_str(description);
    }

    let js = JsConfig {
        map: Some(openapi_mapping),
        root: "#/components/schemas/".into(),
        default_version: schema_version,
        strict_features: cfg.strict_features,
        strict_keywords: schema_version == Version::OpenApi || cfg.strict_keywords,
        ..JsConfig::default()
    };
    let (mut o, file) = extract_tree(&doc, r, &js, |_, _| Vec::new())?;
    let decls = match o.node(file) {
        Node::File { decls } => decls.clone(),
        _ => Vec::new(),
    };
    let mut p = 0;
    for (i, &d) in decls.iter().enumerate() {
        match o.node(d) {
            Node::Package { .. } | Node::ImportDecl { .. } => p = i + 1,
            Node::CommentGroup { .. } | Node::Attribute { .. } => {}
            _ => break,
        }
    }

    let mut out = Vec::new();
    let cg = o.doc_comment(&comment);
    if cfg.pkg_name.is_empty() {
        out.extend(cg);
    } else {
        let name = o.ident(&cfg.pkg_name);
        let pkg = o.push(Node::Package {
            pos: cuecue_format::Pos::NONE,
            name,
        });
        if let Some(cg) = cg {
            o.set_comments(pkg, vec![cg]);
        }
        out.push(pkg);
    }
    out.extend_from_slice(&decls[..p]);
    if let Some(info) = info
        && doc.kind(info) == doc::STRUCT
    {
        let mut elts = Vec::new();
        for (k, v) in doc.fields(info) {
            let label = o.string(k);
            let mut value = syntax(&doc, &mut o, v);
            if k == "title" || k == "version" {
                let def = o.unary(T::Mul, value);
                let s = o.ident("string");
                value = o.binary(T::Or, def, s);
            }
            elts.push(o.field(label, Constraint::None, value));
        }
        let st = o.struct_(elts);
        let label = o.ident("info");
        out.push(o.field(label, Constraint::None, st));
    }
    let body = &decls[p..];
    if let Some(&first) = body.first() {
        o.set_rel(first, RelPos::NewSection);
    }
    out.extend_from_slice(body);
    let new = o.push(Node::File { decls: out });
    let (text, map) = o.print_with_map(new);
    Ok(cuecue::Converted::new(text, map, o.head_lines(new)))
}

/// Like [`extract`], decoding `src` as JSON or, for `.yaml`/`.yml` names, YAML.
pub fn extract_str(name: &str, src: &str, cfg: &Config) -> Result<String, Error> {
    let format = Format::from_name(name);
    let data = format
        .decode(src, FileId(0))
        .map_err(|e| Error::msg(e.to_string()))?;
    extract(&data, name, src, format, cfg)
}

/// Go's `Value.Syntax` of plain data.
pub(crate) fn syntax(doc: &Doc<'_, '_>, o: &mut Out, v: V) -> NodeId {
    match doc.kind(v) {
        doc::STRUCT => {
            let mut elts = Vec::new();
            for (k, x) in doc.fields(v) {
                let label = o.string(k);
                let value = syntax(doc, o, x);
                elts.push(o.field(label, Constraint::None, value));
            }
            o.struct_(elts)
        }
        doc::LIST => {
            let elts = doc
                .items(v)
                .into_iter()
                .map(|x| syntax(doc, o, x))
                .collect();
            o.list(elts)
        }
        k => {
            let kind = match k {
                doc::NULL => T::Null,
                doc::BOOL if doc.as_bool(v) == Some(true) => T::True,
                doc::BOOL => T::False,
                doc::INT => T::Int,
                doc::FLOAT => T::Float,
                _ => T::String,
            };
            o.lit(kind, &doc.literal(v))
        }
    }
}

/// Go's `openAPIMapping`: `#/components/schemas/x` is `#x`, or `#SchemaMap."x"` when `x` is
/// not an identifier (or is `SchemaMap`).
fn openapi_mapping(a: &[String]) -> Result<Vec<Selector>, String> {
    if a.len() != 3 || a[0] != "components" || a[1] != "schemas" {
        return Err(format!(
            "openapi: reference must be of the form \"#/components/schemas/\"; found \"#/{}\"",
            a.join("/")
        ));
    }
    let name = &a[2];
    if name != "SchemaMap" && !name.is_empty() && !label_needs_quoting(name) {
        return Ok(vec![Selector::Def(format!("#{name}"))]);
    }
    Ok(vec![
        Selector::Def("#SchemaMap".into()),
        Selector::Str(name.clone()),
    ])
}
