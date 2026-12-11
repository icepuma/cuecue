//! What loading produces: parsed files, package instances, data files and embedded files.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use cuecue_encoding::{Data, FileId};
use cuecue_syntax::{ParseResult, Span};

use crate::error::LoadError;
use crate::filetype::FileKind;
use crate::modfile::Module;

/// A parsed CUE file. Cloning is cheap: the syntax tree is shared.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct File {
    /// Path in the filesystem; for files of registry modules, the module root joined with the
    /// path in the module.
    pub path: String,
    /// The source, as read.
    pub src: String,
    pub parsed: Arc<ParseResult>,
    /// The package clause, if any.
    pub package: Option<String>,
    /// Import paths, as written.
    pub imports: Vec<String>,
    /// Values injected by `-t` tags and `@embed` attributes, which the host compiles as
    /// extra conjuncts (Go replaces a field value `v` by `v & injected` in the syntax tree).
    pub injections: Vec<Injection>,
    /// The language version the file was parsed with (`None`: the latest).
    pub language_version: Option<String>,
}

/// A value to inject into a [`File`] as an extra conjunct.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Injection {
    /// Offset in [`File::src`]: where the field value starts, or, with `decl`, where the
    /// declaration attribute (`@embed(...)` on its own) starts.
    pub at: u32,
    /// Embed the value in the struct around the attribute instead of unifying it with a
    /// field value.
    pub decl: bool,
    pub value: Injected,
}

/// What an [`Injection`] holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Injected {
    /// CUE source of one expression (a `-t` value). `cue` gives it no position.
    Cue(String),
    /// An embedded file, placed under `labels` (a glob match is keyed by its path). Positions
    /// in its value point into the file. A file of kind [`FileKind::Cue`] holds CUE source
    /// produced by [`LoadConfig::embed_decoder`](crate::LoadConfig::embed_decoder).
    Data { labels: Vec<String>, file: DataFile },
}

/// File contents: text or raw bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Content {
    Text(String),
    Bytes(Vec<u8>),
}

/// A data file (JSON, YAML, TOML, text, ...) named on the command line or embedded with
/// `@embed`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct DataFile {
    /// Path in the filesystem.
    pub path: String,
    pub kind: FileKind,
    pub content: Content,
    /// Read with the protobuf JSON interpretation (`pb:`, `json+pb:`, `yaml+pb:`): hosts
    /// rewrite strings the schema types as numbers or bytes (Go's `jsonpb`).
    pub protobuf: bool,
}

impl DataFile {
    /// The text, if the content is text.
    pub fn text(&self) -> Option<&str> {
        match &self.content {
            Content::Text(s) => Some(s),
            Content::Bytes(_) => None,
        }
    }

    /// Decodes a JSON, JSON Lines, YAML, TOML, INI or XML (Koala) file into a tree with source spans (a YAML or
    /// JSON Lines stream gives one document each). Other kinds are an error.
    pub fn decode(&self, file: FileId) -> Result<Data<'_>, cuecue_encoding::Error> {
        use cuecue_encoding::{ini, json, toml, xml, yaml};
        let Some(src) = self.text() else {
            return Err(decode_error(file, "not a text file"));
        };
        match self.kind {
            FileKind::Json => json::decode(src, file),
            FileKind::Jsonl => json::decode_stream(src, file),
            FileKind::Yaml => yaml::decode_stream(src, file),
            FileKind::Toml => toml::decode(src, file),
            FileKind::Ini(f) => ini::decode(
                src,
                file,
                &f.and_then(ini::Config::flavor).unwrap_or_default(),
            ),
            FileKind::XmlKoala => xml::decode_koala(src, file),
            k => Err(decode_error(
                file,
                &format!("encoding {:?} not supported", k.encoding()),
            )),
        }
    }
}

fn decode_error(file: FileId, msg: &str) -> cuecue_encoding::Error {
    cuecue_encoding::Error {
        file,
        span: None,
        message: msg.to_owned(),
        location: cuecue_encoding::Location::Span,
    }
}

/// What an `@embed` attribute names, relative to the directory of its file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EmbedPattern {
    File(String),
    Glob(String),
}

/// The value of an `@embed` attribute.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EmbedValue {
    /// `@embed(file=...)`.
    File(DataFile),
    /// `@embed(glob=...)`: the matched files keyed by their path relative to the directory of
    /// the embedding file, sorted.
    Glob(Vec<(String, DataFile)>),
}

/// An `@embed` attribute of a file with `@extern(embed)`, resolved by the loader. Like in `cue`,
/// a failure is the value of the field (an evaluation error at the attribute), not a load
/// error.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Embed {
    /// Index of the file in [`Instance::files`].
    pub file: usize,
    /// The span of the `@embed(...)` attribute.
    pub attr: Span,
    pub pattern: Option<EmbedPattern>,
    pub value: Result<EmbedValue, LoadError>,
}

/// A loaded package instance.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Instance {
    /// The argument or import path the instance was loaded from (`""` for files named on the
    /// command line).
    pub import_path: String,
    /// How `cue` names the instance in messages (`./x`, `mod.com/x`, `command-line-arguments`).
    pub display_path: String,
    /// The package name (`_` for files without a package clause).
    pub package: String,
    /// The package directory.
    pub dir: String,
    /// The CUE files: those of ancestor directories first, then by path.
    pub files: Vec<File>,
    /// The module the instance belongs to.
    pub module: Option<Arc<Module>>,
    /// The module's `language.version` (or [`LoadConfig::language_version`](crate::LoadConfig)
    /// outside a module). Hosts switch version-dependent semantics on it.
    pub language_version: Option<String>,
    /// Imported non-builtin packages, by import path as written, sorted.
    pub imports: Vec<(String, Arc<Instance>)>,
    /// Resolved `@embed` attributes.
    pub embeds: Vec<Embed>,
    /// Data files named on the command line, in order.
    pub data: Vec<DataFile>,
    /// How `cue` identifies the instance (Go's `build.Instance.ID()`): the canonical import
    /// path (`mod.com/x@v0`, `mod.com/x@v0:pkg`) of a package named on the command line.
    pub id: String,
    pub(crate) fingerprint: u64,
}

/// The inputs an instance was built from (Go: `instance_sources`), for watching and caching.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Dependencies {
    /// CUE files: the instance's own, its ancestor directories', and those of transitively
    /// imported packages. Sorted.
    pub files: Vec<String>,
    /// Embedded files that were read. Sorted.
    pub embedded: Vec<String>,
    /// `@embed` patterns, as `dir/pattern` paths. Sorted.
    pub embed_patterns: Vec<String>,
    /// Data files named on the command line. Sorted.
    pub data: Vec<String>,
}

impl Instance {
    /// A hash of everything the instance's value depends on: file paths and contents, the
    /// language version, injected tags, embedded and data files, and the fingerprints of its
    /// imports. Two loads with the same fingerprint evaluate the same (incremental evaluation
    /// re-evaluates a package only when this changes).
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    pub(crate) fn compute_fingerprint(&mut self) {
        let mut h = DefaultHasher::new();
        self.package.hash(&mut h);
        self.language_version.hash(&mut h);
        for f in &self.files {
            f.path.hash(&mut h);
            f.src.hash(&mut h);
            f.injections.hash(&mut h);
        }
        for e in &self.embeds {
            e.attr.start.hash(&mut h);
            e.value.as_ref().ok().hash(&mut h);
            e.value.as_ref().err().map(|e| &e.0).hash(&mut h);
        }
        self.data.hash(&mut h);
        for (p, i) in &self.imports {
            p.hash(&mut h);
            i.fingerprint.hash(&mut h);
        }
        self.fingerprint = h.finish();
    }

    /// Every input of the instance, including transitive imports.
    pub fn dependencies(&self) -> Dependencies {
        let mut files = BTreeSet::new();
        let mut embedded = BTreeSet::new();
        let mut patterns = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut stack = vec![self];
        while let Some(i) = stack.pop() {
            for f in &i.files {
                files.insert(f.path.clone());
            }
            for e in &i.embeds {
                let dir = i
                    .files
                    .get(e.file)
                    .map_or("", |f| f.path.rsplit_once('/').map_or("", |(d, _)| d));
                let join = |p: &str| {
                    if dir.is_empty() {
                        p.to_owned()
                    } else {
                        format!("{dir}/{p}")
                    }
                };
                match &e.pattern {
                    Some(EmbedPattern::File(p) | EmbedPattern::Glob(p)) => {
                        patterns.insert(join(p));
                    }
                    None => {}
                }
                match &e.value {
                    Ok(EmbedValue::File(d)) => {
                        embedded.insert(d.path.clone());
                    }
                    Ok(EmbedValue::Glob(v)) => {
                        embedded.extend(v.iter().map(|(_, d)| d.path.clone()));
                    }
                    Err(_) => {}
                }
            }
            for (_, imp) in &i.imports {
                if seen.insert(Arc::as_ptr(imp)) {
                    stack.push(imp);
                }
            }
        }
        Dependencies {
            files: files.into_iter().collect(),
            embedded: embedded.into_iter().collect(),
            embed_patterns: patterns.into_iter().collect(),
            data: {
                let mut d: Vec<String> = self.data.iter().map(|d| d.path.clone()).collect();
                d.sort();
                d
            },
        }
    }

    /// The imported instance for an import path as written, if it is not a builtin package.
    pub fn import(&self, path: &str) -> Option<&Arc<Instance>> {
        self.imports
            .binary_search_by(|(p, _)| p.as_str().cmp(path))
            .ok()
            .map(|i| &self.imports[i].1)
    }

    /// `dir:package`, a key that is unique among the instances of one load.
    pub fn key(&self) -> String {
        format!("{}:{}", self.dir, self.package)
    }
}
