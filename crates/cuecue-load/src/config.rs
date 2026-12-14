//! Loader configuration, the counterpart of Go's `load.Config`.

use std::collections::BTreeMap;

use crate::error::LoadError;

/// A host-supplied value for `@tag(name, var=NAME)` (Go's `load.TagVar`). Values such as
/// `now`, `os`, `cwd`, `username`, `hostname` and `rand` come from the host, so loading
/// stays deterministic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TagVar {
    /// A string, injected as a CUE string literal.
    String(String),
    /// An integer literal such as `42` or `0x1f` (`rand` is a 128-bit hex number in `cue`).
    Int(String),
}

/// How to load instances (Go's `load.Config`). All paths are `/`-separated and relative to the
/// [`FileSystem`](crate::FileSystem) root.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
#[allow(clippy::struct_excessive_bools)] // Go's `load.Config` flags
pub struct LoadConfig {
    /// The working directory; arguments are relative to it. `""` is the filesystem root.
    pub dir: String,
    /// Command mode reported for unsupported file forms. Defaults to `input`.
    pub file_mode: Option<&'static str>,
    /// The module root (the directory holding `cue.mod`). `None` searches upwards from `dir`.
    pub module_root: Option<String>,
    /// The package to load from directories without an explicit `:pkg` qualifier: a name,
    /// `"_"` for files without a package clause, `"*"` for all packages, or `None` for the
    /// package named like the directory (or the only one).
    pub package: Option<String>,
    /// `-t` values: `key=value` injects into `@tag(key)` fields, a bare `key` sets a build tag
    /// for `@if(key)` (or selects a `short=` shorthand).
    pub tags: Vec<String>,
    /// Values for `@tag(name, var=X)` (`cue -T`). `None` leaves such fields alone.
    pub tag_vars: Option<BTreeMap<String, TagVar>>,
    /// Match directories containing data files even without a CUE file
    /// (Go's `Config.DataFiles`). The caller filters [`crate::Instance::other_files`].
    pub data_files: bool,
    /// Include `_test.cue` files.
    pub tests: bool,
    /// Include `_tool.cue` files.
    pub tools: bool,
    /// File contents that replace or add to what the filesystem holds, keyed by path.
    pub overlay: BTreeMap<String, String>,
    /// Directories (relative to the module root, else to `dir`) that `./...` patterns skip.
    pub exclude: Vec<String>,
    /// The language version for files outside any module (a module's `language.version` wins).
    pub language_version: Option<String>,
    /// Leave imports unresolved (Go's `Config.SkipImports`).
    pub skip_imports: bool,
    /// Include every file whatever its `@if` attributes (Go's `Config.AllCUEFiles`).
    pub all_cue_files: bool,
    /// The content of the file argument `-` (Go's `Config.Stdin`); positions name it `-`.
    /// Without it, `-` is read as a file named `-` in the loader's directory.
    pub stdin: Option<String>,
    /// Raw input for `-` when the source can contain arbitrary bytes.
    /// If both are set, the text in [`Self::stdin`] takes precedence.
    pub stdin_bytes: Option<Vec<u8>>,
    /// Decodes embedded files of types the loader does not know (`@embed(type=jsonschema)`,
    /// `openapi`) to CUE source, so hosts can plug in schema converters.
    pub embed_decoder: Option<EmbedDecoder>,
    /// Import search paths for `.proto` files read as CUE (`cue -I`).
    pub proto_paths: Vec<String>,
    /// The package name of `.proto` files read as CUE (`cue -p`); `None`: the last component
    /// of the proto package.
    pub proto_package: Option<String>,
    /// Parse with [`cuecue_syntax::ParseOptions::trace`], printing a trace of every parsed file
    /// to stdout (what `cue` does for `CUE_DEBUG=parsertrace=1`).
    pub parser_trace: bool,
}

/// `(type, content, path relative to the embedding file's directory)` to CUE source, or the
/// error (whose positions follow the attribute's).
#[derive(Clone)]
pub struct EmbedDecoder(
    #[allow(clippy::type_complexity)]
    pub  std::sync::Arc<dyn Fn(&str, &[u8], &str) -> Result<String, LoadError> + Send + Sync>,
);

impl EmbedDecoder {
    pub fn new(
        f: impl Fn(&str, &[u8], &str) -> Result<String, LoadError> + Send + Sync + 'static,
    ) -> Self {
        EmbedDecoder(std::sync::Arc::new(f))
    }
}

impl std::fmt::Debug for EmbedDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EmbedDecoder")
    }
}

impl LoadConfig {
    /// A configuration loading relative to `dir`.
    pub fn new(dir: impl Into<String>) -> LoadConfig {
        LoadConfig {
            dir: dir.into(),
            ..LoadConfig::default()
        }
    }

    #[must_use]
    pub fn with_module_root(mut self, root: impl Into<String>) -> Self {
        self.module_root = Some(root.into());
        self
    }

    #[must_use]
    pub fn with_package(mut self, package: impl Into<String>) -> Self {
        self.package = Some(package.into());
        self
    }

    #[must_use]
    pub fn with_tags<I: IntoIterator<Item = S>, S: Into<String>>(mut self, tags: I) -> Self {
        self.tags.extend(tags.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn with_tag_var(mut self, name: impl Into<String>, value: TagVar) -> Self {
        self.tag_vars
            .get_or_insert_with(BTreeMap::new)
            .insert(name.into(), value);
        self
    }

    #[must_use]
    pub fn with_overlay(mut self, path: impl Into<String>, content: impl Into<String>) -> Self {
        self.overlay.insert(path.into(), content.into());
        self
    }

    pub(crate) fn stdin_data(&self) -> Option<&[u8]> {
        self.stdin
            .as_deref()
            .map(str::as_bytes)
            .or(self.stdin_bytes.as_deref())
    }

    #[must_use]
    pub fn with_stdin(mut self, content: impl Into<String>) -> Self {
        self.stdin = Some(content.into());
        self
    }

    #[must_use]
    pub fn with_exclude(mut self, dir: impl Into<String>) -> Self {
        self.exclude.push(dir.into());
        self
    }
}
