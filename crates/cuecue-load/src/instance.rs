//! What loading produces: parsed files, package instances, data files and embedded files.

use std::collections::{BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use cuecue_encoding::{Data, FileId};
use cuecue_syntax::scope::go_unquote;
use cuecue_syntax::{ParseOptions, ParseResult, Span, parse_file_with};

use crate::error::LoadError;
use crate::filetype::FileKind;
use crate::modfile::Module;

/// Source information for a file generated from a schema or data document.
/// Two revisions can generate the same CUE at different source positions.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileOrigin {
    /// Original document before conversion.
    pub source: Arc<str>,
    /// Ordered pairs of generated CUE offsets and original source offsets.
    pub map: Vec<(u32, u32)>,
    /// Schema interpretation and the generator's file comments, when applicable.
    pub schema: Option<(Interpretation, Vec<String>)>,
}

/// A parsed CUE file. Cloning is cheap: the syntax tree is shared.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct File {
    /// Path in the filesystem; for files of registry modules, the module root joined with the
    /// path in the module.
    pub path: String,
    /// The source, as read.
    pub src: String,
    /// The parse of `src`. Replace the complete file with [`File::parse`] when editing it.
    pub parsed: Arc<ParseResult>,
    /// Original source metadata retained across builds of a generated file.
    pub origin: Option<Arc<FileOrigin>>,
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

impl File {
    /// Parses CUE source `src` of the file at `path` with the given language version (`None`:
    /// the latest). Syntax errors stay in [`File::parsed`].
    pub fn parse(path: String, src: String, language_version: Option<String>) -> File {
        File::parse_traced(path, src, language_version, false)
    }

    /// [`File::parse`], printing a parser trace to stdout if `trace` is set (see
    /// [`ParseOptions::trace`]).
    pub fn parse_traced(
        path: String,
        src: String,
        language_version: Option<String>,
        trace: bool,
    ) -> File {
        let mut opts = ParseOptions::default().with_node_comments();
        opts.trace = trace;
        if let Some(v) = &language_version {
            opts = opts.with_version(v.clone());
        }
        let parsed = parse_file_with(&src, FileId(0), &opts);
        Self::from_parsed(path, src, language_version, parsed)
    }

    fn from_parsed(
        path: String,
        src: String,
        language_version: Option<String>,
        parsed: ParseResult,
    ) -> Self {
        let ast = &parsed.ast;
        let package = ast.file.package.map(|id| ast.name(id.name).to_owned());
        let imports = ast[ast.file.imports]
            .iter()
            .filter_map(|s| go_unquote(s.path.text(&src)))
            .collect();
        File {
            path,
            src,
            parsed: Arc::new(parsed),
            origin: None,
            package,
            imports,
            injections: Vec::new(),
            language_version,
        }
    }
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
    /// Only the path and kind are available from [`crate::Loader::load_sources`].
    Unread,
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
    /// How the decoded data is read: as data (`None`), or as a schema to convert to CUE
    /// (`jsonschema:`, `openapi:`, or detected for [`Interpretation::Auto`]).
    pub interpretation: Option<Interpretation>,
    /// The boolean tags of the qualifier (`jsonschema+strict:`, `openapi+strictKeywords=0:`).
    pub tags: SchemaTags,
}

/// How a data file is interpreted (Go's `build.Interpretation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Interpretation {
    /// Detected from the value: JSON Schema or `OpenAPI`, else plain data (the default for
    /// `.json`, `.yaml`, `.yml`, `.toml` and `.xml` files).
    Auto,
    JsonSchema,
    OpenApi,
}

impl Interpretation {
    /// The interpretation a qualifier names (`auto`, `jsonschema`, `openapi`).
    pub fn from_qualifier(q: &str) -> Option<Interpretation> {
        Some(match q {
            "auto" => Interpretation::Auto,
            "jsonschema" => Interpretation::JsonSchema,
            "openapi" => Interpretation::OpenApi,
            _ => return None,
        })
    }
}

/// The boolean tags of the schema interpretations as written (`None`: not given). Their
/// defaults are Go's (`internal/filetypes`): see [`SchemaTags::resolved`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SchemaTags {
    pub strict: Option<bool>,
    pub strict_keywords: Option<bool>,
    pub strict_features: Option<bool>,
    pub open_only_when_explicit: Option<bool>,
    pub all_schemas: Option<bool>,
}

impl SchemaTags {
    /// Sets tag `name` (Go's `TagSubsidiaryBool` tags); `false` if it is not one.
    pub fn set(&mut self, name: &str, v: bool) -> bool {
        let t = match name {
            "strict" => &mut self.strict,
            "strictKeywords" => &mut self.strict_keywords,
            "strictFeatures" => &mut self.strict_features,
            "openOnlyWhenExplicit" => &mut self.open_only_when_explicit,
            "allSchemas" => &mut self.all_schemas,
            _ => return false,
        };
        *t = Some(v);
        true
    }

    /// The tags with Go's defaults filled in: `strictKeywords` and `strictFeatures` default to
    /// `strict`, the others to `false`.
    #[must_use]
    pub fn resolved(self) -> SchemaTags {
        let strict = self.strict.unwrap_or(false);
        SchemaTags {
            strict: Some(strict),
            strict_keywords: Some(self.strict_keywords.unwrap_or(strict)),
            strict_features: Some(self.strict_features.unwrap_or(strict)),
            open_only_when_explicit: Some(self.open_only_when_explicit.unwrap_or(false)),
            all_schemas: Some(self.all_schemas.unwrap_or(false)),
        }
    }
}

impl DataFile {
    /// The text, if the content is text.
    pub fn text(&self) -> Option<&str> {
        match &self.content {
            Content::Text(s) => Some(s),
            Content::Bytes(_) | Content::Unread => None,
        }
    }

    /// Decodes a binary, text, JSON, JSON Lines, YAML, TOML, INI or XML (Koala) file into a tree with source spans (a YAML or
    /// JSON Lines stream gives one document each). Other kinds are an error.
    pub fn decode(&self, file: FileId) -> Result<Data<'_>, cuecue_encoding::Error> {
        use cuecue_encoding::{ini, json, toml, xml, yaml};
        if matches!(self.kind, FileKind::Binary | FileKind::Text) {
            use cuecue_encoding::{Builder, Kind, Span};
            let (value, len) = match (&self.content, self.kind) {
                (Content::Bytes(bytes), FileKind::Binary) => {
                    (Kind::Bytes(bytes.as_slice().into()), bytes.len())
                }
                (Content::Text(s), FileKind::Binary) => (Kind::Bytes(s.as_bytes().into()), s.len()),
                (Content::Text(s), FileKind::Text) => (
                    Kind::String(s.strip_prefix('\u{feff}').unwrap_or(s).into()),
                    s.len(),
                ),
                _ => return Err(decode_error(file, "no matching file content")),
            };
            let mut b = Builder::new(file);
            let root = b.scalar(value, Span::new(0, u32::try_from(len).unwrap_or(u32::MAX)));
            b.document(root);
            return Ok(b.finish());
        }
        if let FileKind::Unsupported("binarypb" | "go" | "code") = self.kind {
            let name = if self.kind == FileKind::Unsupported("go") {
                "code"
            } else {
                self.kind.encoding()
            };
            return Err(decode_error(
                file,
                &format!("unsupported encoding {name:?}"),
            ));
        }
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
            FileKind::Unsupported("xml") => Err(decode_error(
                file,
                "xml requires a variant, such as: xml+koala",
            )),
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
        context: None,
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
    /// Span of the field value, or None for a declaration attribute.
    pub target: Option<Span>,
    pub pattern: Option<EmbedPattern>,
    pub value: Result<EmbedValue, LoadError>,
}

/// A failed import edge. Keep its source so clients can recover token positions.
#[derive(Clone, Debug)]
pub struct ImportFailure {
    /// File containing the import.
    pub file: File,
    /// Byte offset of the import spec.
    pub offset: u32,
    /// Import path as written.
    pub path: String,
    /// Original error, before the loader adds the import context.
    pub cause: ImportCause,
}

impl ImportFailure {
    /// Go associates the import stack with a package lookup error only.
    pub fn package_stack<'a>(&'a self, root: &'a str) -> Vec<&'a str> {
        let mut stack = vec![root];
        let mut edge = self;
        while let ImportCause::Import(next) = &edge.cause {
            stack.push(&edge.path);
            edge = next;
        }
        if matches!(edge.cause, ImportCause::Syntax(_) | ImportCause::Cycle) {
            stack.clear();
        }
        stack
    }
}

/// Why an import failed.
#[derive(Clone, Debug)]
pub enum ImportCause {
    /// The package could not be loaded.
    Package(Vec<String>),
    /// A package was already on the import stack.
    Cycle,
    /// The imported file has syntax errors.
    Syntax(Vec<File>),
    /// A dependency failed.
    Import(Arc<ImportFailure>),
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
    /// Excluded CUE files, with their path, reason and source if read.
    pub ignored_files: Vec<(String, String, Option<Arc<File>>)>,
    /// Files with syntax errors retained by `Loader::load_each`.
    pub invalid_files: Vec<File>,
    /// Whether completion of the import graph failed.
    pub incomplete: bool,
    /// The first failed import, with its chain of causes.
    pub import_error: Option<Arc<ImportFailure>>,
    /// Non-CUE file names in the package directory.
    pub other_files: Vec<String>,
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
}

/// Import hashes for one borrowed instance graph. Only the lookup uses
/// addresses. The hashes themselves depend on the inputs alone.
#[derive(Debug)]
pub struct ImportFingerprints<'a> {
    root: &'a Instance,
    hashes: HashMap<*const Instance, u64>,
}

impl ImportFingerprints<'_> {
    /// Look up an imported instance in this graph.
    pub fn get(&self, dep: &Instance) -> Option<u64> {
        self.hashes.get(&std::ptr::from_ref(dep)).copied()
    }
}

/// The inputs an instance was built from (Go: `instance_sources`), for watching and caching.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Dependencies {
    /// CUE files: the instance's own, its ancestor directories', and those of transitively
    /// imported packages. Sorted.
    pub files: Vec<String>,
    /// Excluded CUE files in the same graph. Watch these too, since an edit
    /// to a package clause or an `@if` can make a file active. Sorted.
    pub ignored_files: Vec<String>,
    /// Embedded files that were read. Sorted.
    pub embedded: Vec<String>,
    /// `@embed` patterns, as `dir/pattern` paths. Sorted.
    pub embed_patterns: Vec<String>,
    /// Data files named on the command line. Sorted.
    pub data: Vec<String>,
}

impl Instance {
    pub(crate) fn empty() -> Self {
        Self {
            import_path: String::new(),
            display_path: String::new(),
            package: String::new(),
            dir: String::new(),
            files: Vec::new(),
            ignored_files: Vec::new(),
            invalid_files: Vec::new(),
            incomplete: false,
            import_error: None,
            other_files: Vec::new(),
            module: None,
            language_version: None,
            imports: Vec::new(),
            embeds: Vec::new(),
            data: Vec::new(),
            id: String::new(),
        }
    }

    /// A builtin package supplied by the runtime, without source files.
    pub fn builtin(path: &str) -> Self {
        Self {
            import_path: path.into(),
            package: path.rsplit('/').next().unwrap_or(path).into(),
            id: path.into(),
            ..Self::empty()
        }
    }

    /// The standalone instance for a parsed file compiled with an optional import path.
    pub fn from_parsed(path: String, src: String, parsed: ParseResult, import_path: &str) -> Self {
        let file = File::from_parsed(path.clone(), src, None, parsed);
        let mut inst = Self {
            dir: path,
            package: file.package.clone().unwrap_or_else(|| "_".into()),
            files: vec![file],
            ..Self::empty()
        };
        if import_path.is_empty() {
            inst.id = if inst.package == "_" {
                "_".into()
            } else {
                format!(":{}", inst.package)
            };
        } else {
            inst.set_import_path(import_path);
        }
        inst
    }

    /// Apply a build-time import path. A package resolved by the module
    /// loader retains its canonical identity for hidden fields.
    pub fn set_import_path(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        if self.module.is_none() || self.import_path.is_empty() {
            path.clone_into(&mut self.id);
        } else if self.id.is_empty() {
            self.id.clone_from(&self.import_path);
        }
        path.clone_into(&mut self.import_path);
        self.package = cuecue_syntax::scope::import_qualifier(path);
    }

    /// The package identity for hidden fields, including host-built instances.
    pub fn package_id(&self) -> &str {
        if self.id.is_empty() {
            &self.import_path
        } else {
            &self.id
        }
    }

    /// Hash the current build inputs and package metadata, including transitive imports.
    /// Hosts can replace files or dependencies after loading an instance.
    pub fn fingerprint(&self) -> u64 {
        let graph = self.import_fingerprints();
        graph.root.input_hash(&graph.hashes)
    }

    /// Compute the hashes of all imports once for this build. The loader
    /// rejects cycles. Visit shared dependencies before their importers.
    pub fn import_fingerprints(&self) -> ImportFingerprints<'_> {
        let mut hashes = HashMap::new();
        let mut stack: Vec<_> = self
            .imports
            .iter()
            .map(|(_, dep)| (dep.as_ref(), false))
            .collect();
        while let Some((inst, ready)) = stack.pop() {
            let key = std::ptr::from_ref(inst);
            if hashes.contains_key(&key) {
                continue;
            }
            if ready {
                hashes.insert(key, inst.input_hash(&hashes));
            } else {
                stack.push((inst, true));
                stack.extend(inst.imports.iter().map(|(_, dep)| (dep.as_ref(), false)));
            }
        }
        ImportFingerprints { root: self, hashes }
    }

    fn input_hash(&self, imports: &HashMap<*const Self, u64>) -> u64 {
        let mut h = DefaultHasher::new();
        self.package.hash(&mut h);
        self.dir.hash(&mut h);
        // A cached import also supplies the public build instance. Keep
        // changes to its module and directory listing visible after reload.
        self.module.hash(&mut h);
        self.other_files.hash(&mut h);
        self.ignored_files.len().hash(&mut h);
        for (path, reason, file) in &self.ignored_files {
            path.hash(&mut h);
            reason.hash(&mut h);
            file.as_ref()
                .map(|f| (&f.src, &f.language_version))
                .hash(&mut h);
        }
        self.package_id().hash(&mut h);
        self.language_version.hash(&mut h);
        for f in &self.files {
            f.path.hash(&mut h);
            f.src.hash(&mut h);
            f.origin.hash(&mut h);
            f.parsed.diagnostics.is_empty().hash(&mut h);
            f.language_version.hash(&mut h);
            f.imports.hash(&mut h);
            f.injections.hash(&mut h);
        }
        for e in &self.embeds {
            e.file.hash(&mut h);
            e.attr.hash(&mut h);
            e.target.hash(&mut h);
            e.value.as_ref().ok().hash(&mut h);
            e.value
                .as_ref()
                .err()
                .map(LoadError::message_with_context)
                .hash(&mut h);
        }
        self.data.hash(&mut h);
        for (p, i) in &self.imports {
            p.hash(&mut h);
            imports[&Arc::as_ptr(i)].hash(&mut h);
        }
        h.finish()
    }

    /// Every input of the instance, including transitive imports.
    pub fn dependencies(&self) -> Dependencies {
        let mut files = BTreeSet::new();
        let mut ignored_files = BTreeSet::new();
        let mut embedded = BTreeSet::new();
        let mut patterns = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut stack = vec![self];
        while let Some(i) = stack.pop() {
            for f in &i.files {
                files.insert(f.path.clone());
            }
            ignored_files.extend(i.ignored_files.iter().map(|(path, _, _)| path.clone()));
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
        // A file ignored in an ancestor directory of one package can
        // already be active in another package of the same graph.
        ignored_files.retain(|p| !files.contains(p));
        Dependencies {
            files: files.into_iter().collect(),
            ignored_files: ignored_files.into_iter().collect(),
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
