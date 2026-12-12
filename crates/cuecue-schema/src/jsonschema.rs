//! JSON Schema to CUE: a port of Go's `encoding/jsonschema` `Extract` (v0.18.0).
//!
//! The input is a [`Data`] tree from `cuecue-encoding` (JSON or YAML) and the output is CUE
//! source text, byte-identical to `cue import jsonschema:` / `jsonschema.Extract` + `cue fmt`.
//! The conversion is a single walk over the data tree that builds a `cuecue-format` syntax tree
//! (with the extra passes Go makes when a `$ref` points at a schema not yet seen).
//!
//! ```
//! use cuecue_schema::jsonschema::{self, Config};
//!
//! let src = r#"{"type": "object", "properties": {"a": {"type": "string"}}}"#;
//! let cue = jsonschema::extract_str("schema.json", src, &Config::default()).unwrap();
//! assert_eq!(cue, "a?: string\n...\n");
//! ```

mod array;
pub(crate) mod builder;
mod combinator;
mod constraints;
mod decode;
pub(crate) mod doc;
mod object;
mod refs;
mod scalar;

use std::fmt;

use cuecue_encoding::{Data, FileId};

pub use crate::path::{CuePath, Selector};
pub use crate::url::Url;
pub(crate) use decode::extract_tree;
pub(crate) use doc::Doc;
pub use doc::Format;

/// A JSON Schema dialect (Go's `jsonschema.Version`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Version {
    /// No version given: [`DEFAULT_VERSION`] applies.
    #[default]
    Unknown,
    Draft4,
    Draft6,
    Draft7,
    Draft2019_09,
    Draft2020_12,
    /// `OpenAPI` 3.0 schema objects.
    OpenApi,
    /// Kubernetes API schemas (`OpenAPI` with `x-kubernetes-*` keywords).
    KubernetesApi,
    /// Kubernetes CRD schemas.
    KubernetesCrd,
}

/// The version used when there is no `$schema` and no [`Config::default_version`].
pub const DEFAULT_VERSION: Version = Version::Draft2020_12;

impl Version {
    const JSON_SCHEMA: [Version; 5] = [
        Version::Draft4,
        Version::Draft6,
        Version::Draft7,
        Version::Draft2019_09,
        Version::Draft2020_12,
    ];

    /// Go's `ParseVersion`: a `$schema` URI, with or without a trailing `#`.
    pub fn parse(uri: &str) -> Result<Version, String> {
        let uri = uri.strip_suffix('#').unwrap_or(uri);
        Version::JSON_SCHEMA
            .into_iter()
            .find(|v| v.as_str().trim_end_matches('#') == uri)
            .ok_or_else(|| "$schema URI not recognized".to_owned())
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Version::Unknown => "unknown",
            Version::Draft4 => "http://json-schema.org/draft-04/schema#",
            Version::Draft6 => "http://json-schema.org/draft-06/schema#",
            Version::Draft7 => "http://json-schema.org/draft-07/schema#",
            Version::Draft2019_09 => "https://json-schema.org/draft/2019-09/schema",
            Version::Draft2020_12 => "https://json-schema.org/draft/2020-12/schema",
            Version::OpenApi => "OpenAPI 3.0",
            Version::KubernetesApi => "Kubernetes API",
            Version::KubernetesCrd => "Kubernetes CRD",
        }
    }

    fn bit(self) -> u16 {
        1 << self as u16
    }

    pub(crate) fn is(self, set: VersionSet) -> bool {
        set.0 & self.bit() != 0
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A set of versions (Go's `versionSet`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VersionSet(u16);

impl VersionSet {
    pub(crate) const ALL: VersionSet = VersionSet(0b11_1110);
    pub(crate) const OPENAPI: VersionSet = VersionSet(1 << Version::OpenApi as u16);
    pub(crate) const K8S_API: VersionSet = VersionSet(1 << Version::KubernetesApi as u16);
    pub(crate) const K8S_CRD: VersionSet = VersionSet(1 << Version::KubernetesCrd as u16);
    pub(crate) const K8S: VersionSet = VersionSet(Self::K8S_API.0 | Self::K8S_CRD.0);
    pub(crate) const OPENAPI_LIKE: VersionSet = VersionSet(Self::OPENAPI.0 | Self::K8S.0);

    pub(crate) const fn or(self, o: VersionSet) -> VersionSet {
        VersionSet(self.0 | o.0)
    }

    /// Go's `vfrom`.
    pub(crate) const fn from(v: Version) -> VersionSet {
        VersionSet(Self::ALL.0 & !((1 << v as u16) - 1))
    }

    /// Go's `vto`.
    pub(crate) const fn to(v: Version) -> VersionSet {
        VersionSet(Self::ALL.0 & ((1 << (v as u16 + 1)) - 1))
    }

    /// Go's `vbetween`.
    pub(crate) const fn between(a: Version, b: Version) -> VersionSet {
        VersionSet(Self::from(a).0 & Self::to(b).0)
    }
}

/// The location of a schema, passed to [`Config::map_ref`] (Go's `SchemaLoc`).
#[derive(Clone, Debug)]
pub struct SchemaLoc {
    /// The canonical URI of the schema.
    pub id: Url,
    /// Whether the schema is defined in the input; then [`SchemaLoc::path`] is its location.
    pub is_local: bool,
    pub path: CuePath,
}

impl fmt::Display for SchemaLoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_local {
            write!(f, "id={} localPath={}", self.id, self.path)
        } else {
            write!(f, "id={}", self.id)
        }
    }
}

/// Maps a schema location to an import path (empty for the generated file) and a CUE path.
pub type MapRefFn = dyn Fn(&SchemaLoc) -> Result<(String, CuePath), String>;

/// Go's deprecated `Config.Map`: maps the JSON Pointer tokens of a local schema to CUE path
/// selectors. Kept for `OpenAPI`, which maps `#/components/schemas/x` this way.
pub(crate) type MapFn = fn(&[String]) -> Result<Vec<Selector>, String>;

/// Options for [`extract`] (Go's `jsonschema.Config`).
#[derive(Default)]
#[non_exhaustive]
pub struct Config {
    /// Adds a `package` clause.
    pub pkg_name: String,
    /// The URI of the source (`$id` of the root); defaults to [`DEFAULT_ROOT_ID`].
    pub id: String,
    /// A JSON reference to the schemas to extract, e.g. `#/components/schemas/`: each member of
    /// the object there is a schema (or, with [`Config::single_root`], it is one schema).
    pub root: String,
    pub single_root: bool,
    /// JSON references of schemas to extract, each placed by [`Config::map_ref`]. Overrides
    /// [`Config::root`].
    pub roots: Option<Vec<String>>,
    pub allow_non_existent_root: bool,
    /// Where schemas and `$ref` targets go in CUE; [`default_map_ref`] if unset.
    pub map_ref: Option<Box<MapRefFn>>,
    pub(crate) map: Option<MapFn>,
    /// Go's experimental `Config.Base`: the skeleton of the output, whose fields come first,
    /// in order; a `_` in it is a position a schema can be put at (via [`Config::map_ref`]).
    pub(crate) base: Option<Vec<(String, builder::Base)>>,
    /// `StrictFeatures` and `StrictKeywords` together.
    pub strict: bool,
    /// Report unsupported features instead of ignoring them.
    pub strict_features: bool,
    /// Report unknown keywords.
    pub strict_keywords: bool,
    /// Only add `...` to structs that `additionalProperties` (or, for CRDs,
    /// `x-kubernetes-preserve-unknown-fields`) opens. Implied for Kubernetes versions.
    pub open_only_when_explicit: bool,
    /// The version when there is no `$schema`; [`DEFAULT_VERSION`] if unknown.
    pub default_version: Version,
    /// The CUE language version the output must parse at (`v0.14.0` etc.); empty means the
    /// current one. Older targets get prefix aliases and bound pairs instead of `==`.
    pub target_language_version: String,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("pkg_name", &self.pkg_name)
            .field("root", &self.root)
            .field("default_version", &self.default_version)
            .finish_non_exhaustive()
    }
}

/// The root ID used when [`Config::id`] is empty.
pub const DEFAULT_ROOT_ID: &str = "https://cue.jsonschema.invalid";
pub(crate) const DEFAULT_ROOT_ID_HOST: &str = "cue.jsonschema.invalid";

/// Go's `DefaultMapRef`.
pub fn default_map_ref(loc: &SchemaLoc) -> Result<(String, CuePath), String> {
    refs::default_map_ref(loc, None)
}

/// One extraction error: a message and the input position it refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub message: String,
    /// `file:line:col`, `file` (a whole document) or empty.
    pub position: String,
    pub(crate) offset: Option<u32>,
    pub(crate) has_pos: bool,
}

/// Extraction failed (Go's `errors.Error` list).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// In the order the decoder found them.
    pub diagnostics: Vec<Diagnostic>,
}

impl Error {
    pub(crate) fn msg(message: impl Into<String>) -> Error {
        Error {
            diagnostics: vec![Diagnostic {
                message: message.into(),
                position: String::new(),
                offset: None,
                has_pos: false,
            }],
        }
    }

    /// Go's `errors.Details`: sorted by position, deduplicated, one `msg:\n    pos\n` each.
    pub fn details(&self) -> String {
        let mut a: Vec<&Diagnostic> = self.diagnostics.iter().collect();
        a.sort_by(|x, y| {
            (x.has_pos, x.offset)
                .cmp(&(y.has_pos, y.offset))
                .then_with(|| x.message.cmp(&y.message))
        });
        a.dedup_by(|x, y| x.offset == y.offset && x.has_pos == y.has_pos && x.message == y.message);
        let mut out = String::new();
        for d in a {
            out.push_str(&d.message);
            if d.position.is_empty() {
                out.push('\n');
            } else {
                out.push_str(":\n    ");
                out.push_str(&d.position);
                out.push('\n');
            }
        }
        out
    }
}

impl fmt::Display for Error {
    /// Go's `err.Error()`: the first message, plus a count of the others.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.diagnostics.as_slice() {
            [] => f.write_str("no errors"),
            [d] => f.write_str(&d.message),
            [d, rest @ ..] => write!(f, "{} (and {} more errors)", d.message, rest.len()),
        }
    }
}

impl std::error::Error for Error {}

/// Converts the JSON Schema in the first document of `data` (decoded from `src`, a file named
/// `name` in format `format`) to CUE source.
pub fn extract(
    data: &Data<'_>,
    name: &str,
    src: &str,
    format: Format,
    cfg: &Config,
) -> Result<String, Error> {
    extract_with_map(data, name, src, format, cfg).map(|(s, _)| s)
}

/// Like [`extract`], plus a map from the generated CUE back to the schema: pairs of an
/// offset in the CUE text (where a constraint starts) and the offset in `src` of the keyword
/// value it was decoded from, ordered by CUE offset. An error at a CUE offset belongs to
/// the last pair at or before it; a source offset of `u32::MAX` means no position (text
/// Go's decoder gives none, such as the `string` of `type: string`).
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
    let (mut out, file) = extract_tree(&doc, doc.root(), cfg, |_, _| Vec::new())?;
    let (text, map) = out.print_with_map(file);
    Ok(cuecue::Converted::new(text, map, out.head_lines(file)))
}

/// Like [`extract`], decoding `src` as JSON or, for `.yaml`/`.yml` names, YAML.
pub fn extract_str(name: &str, src: &str, cfg: &Config) -> Result<String, Error> {
    let format = Format::from_name(name);
    let data = format
        .decode(src, FileId(0))
        .map_err(|e| Error::msg(e.to_string()))?;
    extract(&data, name, src, format, cfg)
}

/// Like [`extract_with_map`], decoding `src` as [`extract_str`] does.
pub fn extract_str_with_map(
    name: &str,
    src: &str,
    cfg: &Config,
) -> Result<(String, Vec<(u32, u32)>), Error> {
    let format = Format::from_name(name);
    let data = format
        .decode(src, FileId(0))
        .map_err(|e| Error::msg(e.to_string()))?;
    extract_with_map(&data, name, src, format, cfg)
}
