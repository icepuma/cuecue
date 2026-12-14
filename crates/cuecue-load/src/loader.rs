//! The loader: arguments and import paths to instances (Go's `load.Instances`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{self, Write as _};
use std::sync::Arc;

use cuecue_syntax::scope::go_unquote;
use cuecue_syntax::{Diagnostic, SourceMap};

use crate::args::{Inputs, PackageMatch};
use crate::cache::ParseCache;
use crate::config::LoadConfig;
use crate::embed;
use crate::error::{ErrorKind, ErrorPos, LoadError};
use crate::fs::{FileSystem, Overlay};
use crate::instance::{
    DataFile, Embed, EmbedValue, File, ImportCause, ImportFailure, Injected, Injection, Instance,
};
use crate::modfile::{Module, parse_module};
use crate::package::{Built, Loc, Mode, Request};
use crate::path::{ImportPath, base, join, parent, rel, resolve, within};
use crate::resolver::{ModuleResolver, ResolvedPackage};

/// A package directory to load: its base (module root or `cue.mod/{gen,usr,pkg}`), then the
/// directory itself.
type PkgDir = (String, String);

/// Why a directory was not visited by a `./...` pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SkipReason {
    /// The name starts with `.`.
    Dot,
    /// The name starts with `_`.
    Underscore,
    /// Named `testdata`.
    Testdata,
    /// Holds its own `cue.mod`.
    NestedModule,
    /// Could not be listed.
    Unreadable,
    /// Listed in [`LoadConfig::exclude`].
    Excluded,
}

/// A directory with CUE files that a `./...` pattern skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkippedDir {
    /// Relative to the module root (or the working directory outside a module).
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Clone)]
struct FailedImport {
    diagnostic: LoadError,
    cause: ImportCause,
}

impl From<LoadError> for FailedImport {
    fn from(diagnostic: LoadError) -> Self {
        Self {
            cause: ImportCause::Package(vec![diagnostic.message_with_context().into_owned()]),
            diagnostic,
        }
    }
}

struct CachedImport {
    result: Result<Arc<Instance>, FailedImport>,
    tags: BTreeSet<String>,
}

/// Loads instances from a filesystem. One loader caches directory scans, parsed files and
/// imported packages; create a new one (sharing a [`ParseCache`]) to see filesystem changes.
pub struct Loader<'a> {
    pub(crate) fs: Overlay<'a>,
    pub(crate) cfg: LoadConfig,
    /// The working directory.
    pub(crate) dir: String,
    /// The module root: the nearest directory with a `cue.mod`.
    pub(crate) root: Option<String>,
    pub(crate) module: Option<Arc<Module>>,
    pub(crate) module_err: Option<LoadError>,
    pub(crate) resolver: Option<&'a dyn ModuleResolver>,
    pub(crate) cache: Arc<ParseCache>,
    /// Parsed files of this load by path.
    pub(crate) files: RefCell<HashMap<String, Arc<File>>>,
    pub(crate) used_tags: RefCell<BTreeSet<String>>,
    pub(crate) source_only: bool,
    embed_sources: RefCell<embed::SourceCache>,
    imports: RefCell<HashMap<String, CachedImport>>,
    pub(crate) loading: RefCell<Vec<String>>,
    pub(crate) skipped: RefCell<Vec<SkippedDir>>,
}

impl fmt::Debug for Loader<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loader")
            .field("dir", &self.dir)
            .field("root", &self.root)
            .field("module", &self.module)
            .finish_non_exhaustive()
    }
}

/// Whether an import path names a builtin package (no dot in the first element).
pub fn is_builtin(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or(path);
    !first.is_empty() && !first.contains('.')
}

impl<'a> Loader<'a> {
    /// A loader for the module containing directory `cwd` (or no module).
    pub fn new(fs: &'a dyn FileSystem, cwd: &str) -> Loader<'a> {
        Loader::with_config(fs, LoadConfig::new(cwd))
    }

    /// A loader with the given configuration. Problems with `cue.mod/module.cue` are reported
    /// by the first load.
    pub fn with_config(fs: &'a dyn FileSystem, mut cfg: LoadConfig) -> Loader<'a> {
        let overlay = std::mem::take(&mut cfg.overlay);
        let fs = Overlay {
            base: fs,
            files: overlay,
        };
        let dir = resolve("", &cfg.dir).unwrap_or_default();
        let root = match &cfg.module_root {
            Some(r) => Some(resolve("", r).unwrap_or_default()),
            None => find_root(&fs, &dir),
        };
        let mut module = None;
        let mut module_err = None;
        if let Some(r) = &root {
            let mf = join(&join(r, "cue.mod"), "module.cue");
            if let Ok(src) = fs.read_file(&mf) {
                match parse_module(r, &src, &fs.display_path(&mf), &dir) {
                    Ok(m) => module = Some(Arc::new(m)),
                    Err(e) => module_err = Some(e),
                }
            }
        }
        Loader {
            fs,
            cfg,
            dir,
            root,
            module,
            module_err,
            resolver: None,
            cache: Arc::new(ParseCache::default()),
            files: RefCell::default(),
            used_tags: RefCell::default(),
            source_only: false,
            embed_sources: RefCell::default(),
            imports: RefCell::default(),
            loading: RefCell::default(),
            skipped: RefCell::default(),
        }
    }

    /// Resolves imports of dependency modules (registry modules) with `r`.
    #[must_use]
    pub fn with_resolver(mut self, r: &'a dyn ModuleResolver) -> Self {
        self.resolver = Some(r);
        self
    }

    /// Shares a parse cache with other loads.
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<ParseCache>) -> Self {
        self.cache = cache;
        self
    }

    /// The main module, if `cue.mod/module.cue` was found and valid.
    pub fn module(&self) -> Option<&Arc<Module>> {
        self.module.as_ref()
    }

    /// The module root (the directory holding `cue.mod`), if any.
    pub fn module_root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// Go's `checkVersionAttr`: the file at `path`, parsed as `ast` from `src`, may not carry a
    /// `@version` attribute while the module it belongs to (found by walking up from it)
    /// declares a language version, as the module file decides the version of its files.
    /// Returns the attribute's offset and the message, which names the module file relative to
    /// the loader's directory when within it, else absolute.
    pub fn version_attr_error(
        &self,
        path: &str,
        src: &str,
        ast: &cuecue_syntax::Ast,
    ) -> Option<(u32, String)> {
        self.version_attr_in(&self.fs, true, path, src, ast)
    }

    /// [`Loader::version_attr_error`] for the file at `path` of `loc`, as a load error.
    pub(crate) fn check_version_attr(
        &self,
        loc: &Loc<'_>,
        path: &str,
        file: &File,
    ) -> Result<(), LoadError> {
        match self.version_attr_in(loc.fs, !loc.external(), path, &file.src, &file.parsed.ast) {
            Some((at, msg)) => {
                let mut e = LoadError::at(msg, self.pos(loc, file, at));
                e.2 = ErrorKind::LanguageVersion;
                Err(e)
            }
            None => Ok(()),
        }
    }

    /// [`Loader::version_attr_error`] for a file of `fs`; `main` says whether `fs` is the main
    /// filesystem, whose module root's module file is already parsed.
    fn version_attr_in(
        &self,
        fs: &dyn FileSystem,
        main: bool,
        path: &str,
        src: &str,
        ast: &cuecue_syntax::Ast,
    ) -> Option<(u32, String)> {
        // Go's `internal.VersionAttr`: a `@version` among the attributes before the package
        // clause.
        let before = ast.file.package.map_or(u32::MAX, |p| p.span.start);
        let a = ast[ast.file.attrs]
            .iter()
            .take_while(|a| a.span.start < before)
            .find(|a| a.name(src) == "version")?;
        if path == "-" {
            return None;
        }
        let root = find_root(fs, parent(path).unwrap_or(""))?;
        let mf = join(&join(&root, "cue.mod"), "module.cue");
        let declared = match &self.module {
            Some(m) if main && self.root.as_deref() == Some(root.as_str()) => {
                m.language_version.clone()
            }
            _ => {
                parse_module(&root, &fs.read_file(&mf).ok()?, &mf, &self.dir)
                    .ok()?
                    .language_version
            }
        }
        .filter(|v| !v.is_empty())?;
        let shown = if within(&mf, &self.dir) {
            rel(&mf, &self.dir).to_owned()
        } else if mf.starts_with('/') {
            mf
        } else {
            format!("/{mf}")
        };
        Some((
            a.span.start,
            format!(
                "the @version attribute cannot be used in a file of the module whose {shown} \
                 declares language version {declared}; the module file decides the version of \
                 its files"
            ),
        ))
    }

    /// Directories with CUE files that `./...` patterns skipped so far, sorted by path.
    pub fn skipped_dirs(&self) -> Vec<SkippedDir> {
        let mut v = self.skipped.borrow().clone();
        v.sort_by(|a, b| a.path.cmp(&b.path));
        v.dedup();
        v
    }

    /// Loads the instances named by `cue`-style arguments (Go's `load.Instances`): directories
    /// (`.`, `./x`, `./x:pkg`, `./...`), import paths (`mod.com/x`), and files (`a.cue`,
    /// `data.json`, `yaml: data.txt`), which together form one more instance. No arguments
    /// means `.`. Imports are loaded too ([`Instance::imports`]), tags injected and `@embed`s
    /// resolved.
    pub fn load(&self, args: &[String]) -> Result<Vec<Instance>, LoadError> {
        self.load_instances(args, Inputs::All, None)
    }

    /// Loads source trees for editor navigation, including files with syntax
    /// errors in [`Instance::files`]. Resolves every available import even when
    /// another fails. Embedded JSON and YAML retain their original text. Other
    /// embedded files have [`crate::Content::Unread`]. These instances omit
    /// injections and are unsuitable for evaluation.
    ///
    /// # Errors
    /// Returns errors that prevent package selection or reading the requested sources.
    pub fn load_sources(mut self, args: &[String]) -> Result<Vec<Instance>, LoadError> {
        // Cached strict loads can contain failures from unrelated imports.
        self.imports.get_mut().clear();
        self.source_only = true;
        self.load(args)
    }

    /// Package inputs for `cue fmt`. The loader checks the imports and tags
    /// without resolving dependencies or reading embedded data. Return the
    /// path relative to the working directory alongside each parsed file.
    ///
    /// # Errors
    /// Returns package loading errors before the formatter writes any files.
    pub fn files_for_format(&self, args: &[String]) -> Result<Vec<(String, File)>, LoadError> {
        let instances = self.load_instances(args, Inputs::CueSource, None)?;
        if instances.is_empty() {
            return Err(LoadError::new("invalid args"));
        }
        let loc = self.main_loc();
        let mut files = Vec::new();
        for inst in instances {
            for file in inst.files {
                if inst.import_path.is_empty()
                    || file.path == "-"
                    || parent(&file.path) == Some(&inst.dir)
                {
                    let name = self.display(&loc, &file.path);
                    files.push((name, file));
                }
            }
        }
        Ok(files)
    }

    /// Go's `build.Instance` checks import strings even with `SkipImports`.
    /// Import paths use Go string quoting, after the CUE syntax check.
    fn check_imports(&self, instances: &[Instance]) -> Result<(), LoadError> {
        let loc = self.main_loc();
        let mut empty = LoadError::new("empty import path");
        let mut errors = Vec::new();
        for file in instances.iter().flat_map(|i| &i.files) {
            if !file.parsed.diagnostics.is_empty() {
                continue;
            }
            let ast = &file.parsed.ast;
            for spec in &ast[ast.file.imports] {
                let lit = spec.path.text(&file.src);
                match cuecue_syntax::go::unquote(lit.as_bytes()) {
                    Some(path) if !path.is_empty() => continue,
                    None => {
                        let name = if file.path == "-" {
                            "-".to_owned()
                        } else {
                            format!("/{}", file.path)
                        };
                        errors.push(LoadError::at(
                            format!("{name}: parser returned invalid quoted string: <{lit}>"),
                            self.pos(&loc, file, spec.path.start),
                        ));
                    }
                    Some(_) => {}
                }
                empty.1.extend(self.pos(&loc, file, spec.span.start));
            }
        }
        if !empty.1.is_empty() {
            errors.insert(0, empty);
        }
        LoadError::join(errors).map_or(Ok(()), Err)
    }

    /// Like [`Loader::load`], but each instance comes with the errors of its own loading
    /// (Go's `build.Instance.Err`) rather than failing the others: a file that does not parse
    /// is left out of [`Instance::files`] and reported, and so is an import nobody provides.
    /// An argument that names no instance still fails the whole load.
    pub fn load_each(
        &self,
        args: &[String],
    ) -> Result<Vec<(Instance, Option<LoadError>)>, LoadError> {
        let mut errors = Vec::new();
        let instances = self.load_instances(args, Inputs::All, Some(&mut errors))?;
        Ok(instances.into_iter().zip(errors).collect())
    }

    fn finish_each(&self, inst: &mut Instance) -> Option<LoadError> {
        let loc = self.main_loc();
        let mut errs = Vec::new();
        inst.invalid_files = inst
            .files
            .extract_if(.., |f| match f.parsed.diagnostics.first() {
                Some(d) => {
                    errs.push(self.syntax_error(&loc, f, d));
                    true
                }
                None => false,
            })
            .collect();
        // Go finalizes a directory's file set before adding syntax to
        // the build. Named files go directly through build.Complete.
        if !inst.import_path.is_empty() && !errs.is_empty() {
            inst.id = self.id(inst);
        } else {
            if let Err(e) = self.finish(inst) {
                errs.push(e);
            }
            inst.incomplete = !errs.is_empty();
        }
        LoadError::join(errs)
    }

    fn load_instances(
        &self,
        args: &[String],
        inputs: Inputs,
        errors: Option<&mut Vec<Option<LoadError>>>,
    ) -> Result<Vec<Instance>, LoadError> {
        self.used_tags.borrow_mut().clear();
        if let Some(e) = &self.module_err {
            return Err(e.clone());
        }
        if inside_cue_mod(&self.dir) {
            return Err(LoadError::new(
                "cannot load packages inside the cue.mod directory",
            ));
        }
        let dot = [".".to_owned()];
        let args = if args.is_empty() { &dot[..] } else { args };
        // Go's `Config.normalizeArgs`: an absolute argument is made relative to the working
        // directory, so `/m/pkg` loads like `./pkg`.
        let args: Vec<String> = args
            .iter()
            .map(|a| match crate::path::resolve("", a) {
                Some(p) if a.starts_with('/') => {
                    format!("./{}", crate::path::rel_path(&self.dir, &p))
                }
                _ => a.clone(),
            })
            .collect();
        let (pkgs, files) = crate::args::split_args(&args);
        if let Some(abs) = self.absolute_package(&pkgs)? {
            let args: Vec<String> = args
                .iter()
                .map(|a| {
                    if pkgs.first().is_some_and(|p| std::ptr::eq(*p, a.as_str())) {
                        abs.import_path.clone()
                    } else {
                        a.clone()
                    }
                })
                .collect();
            let mut cfg = self.cfg.clone();
            cfg.module_root = Some(abs.module_root.clone());
            cfg.overlay.clone_from(&self.fs.files);
            let mut loader = Loader::with_config(self.fs.base, cfg)
                .with_resolver(&*abs.resolver)
                .with_cache(Arc::clone(&self.cache));
            loader.source_only = self.source_only;
            return loader.load_instances(&args, inputs, errors);
        }
        let mut out = Vec::new();
        let mut failed_match = None;
        for a in pkgs {
            match self.load_pkg_arg(a)? {
                PackageMatch::Found(instances) => out.extend(instances),
                PackageMatch::Failed(err) => {
                    failed_match.get_or_insert(err);
                }
            }
        }
        if !files.is_empty() {
            out.push(self.load_files(&files, inputs)?);
        }
        let mut failures = Vec::new();
        if !self.source_only
            && let Err(e) = self.check_imports(&out)
        {
            failures.push(e);
        }
        // Local imports can use build tags. Resolve them before checking for
        // unused tags. Only the requested packages receive @tag values.
        if inputs == Inputs::All {
            if let Some(list) = errors {
                list.extend(out.iter_mut().map(|inst| self.finish_each(inst)));
            } else if let Err(e) = out.iter_mut().try_for_each(|inst| self.finish(inst)) {
                failures.push(e);
            }
        }
        if !self.source_only
            && let Err(e) = self.inject_tags(&mut out)
        {
            failures.insert(0, e);
            // Without tag values the caller cannot build these files. Include
            // the syntax errors it would otherwise report during compilation.
            let loc = self.main_loc();
            for file in out.iter().flat_map(|i| &i.files) {
                if let Some(d) = file.parsed.diagnostics.first() {
                    failures.push(self.syntax_error(&loc, file, d));
                }
            }
        }
        if let Some(err) = failed_match {
            failures.insert(0, err);
        }
        if let Some(e) = LoadError::join(failures) {
            return Err(e);
        }
        Ok(out)
    }

    /// Like [`Loader::load`], but relative paths are relative to the filesystem root, not to
    /// the loader's directory (which then only locates the module).
    pub fn load_args(&self, args: &[String]) -> Result<Vec<Instance>, LoadError> {
        let (_, files) = crate::args::split_args(args);
        let args: Vec<String> = args
            .iter()
            .map(|a| {
                let file = files.iter().any(|f| std::ptr::eq(*f, a.as_str()));
                from_root(&self.dir, a, file)
            })
            .collect();
        self.load(&args)
    }

    /// Loads an imported package (not a builtin one), with its own imports.
    pub fn load_import(&self, path: &str) -> Result<Instance, LoadError> {
        if let Some(e) = &self.module_err {
            return Err(e.clone());
        }
        self.import(path).map(|i| (*i).clone())
    }

    // ---- files ----

    /// How `cue` shows a path: relative to the working directory, or under the module's
    /// display root.
    pub(crate) fn display(&self, loc: &Loc<'_>, path: &str) -> String {
        if path == "-" {
            return path.to_owned();
        }
        if let Some(r) = loc.display_root {
            return join(r, path);
        }
        if within(path, &self.dir) {
            let r = rel(path, &self.dir);
            // Like `cue/errors`: no `./` before a path that starts with a dot.
            return if r.is_empty() {
                ".".into()
            } else if r.starts_with('.') {
                r.to_owned()
            } else {
                format!("./{r}")
            };
        }
        let mut up = String::new();
        let mut d = self.dir.as_str();
        while !within(path, d) {
            up.push_str("../");
            d = parent(d).unwrap_or("");
        }
        format!("{up}{}", rel(path, d))
    }

    #[allow(clippy::unnecessary_wraps)] // callers pass it on as an optional position
    pub(crate) fn pos(&self, loc: &Loc<'_>, file: &File, offset: u32) -> Option<ErrorPos> {
        let lc = SourceMap::new(&file.src).line_col(offset);
        let path = match loc.display_root {
            Some(_) => file.path.clone(),
            None => self.display(loc, &file.path),
        };
        Some(ErrorPos {
            path,
            line: lc.line,
            col: lc.col,
        })
    }

    pub(crate) fn syntax_error(&self, loc: &Loc<'_>, file: &File, d: &Diagnostic) -> LoadError {
        LoadError::at(d.message.clone(), self.pos(loc, file, d.span.start))
    }

    pub(crate) fn main_loc(&self) -> Loc<'_> {
        Loc {
            fs: &self.fs,
            display_root: None,
            module: self.module.clone(),
            version: self.version(),
            dep: None,
        }
    }

    fn version(&self) -> Option<String> {
        match &self.module {
            Some(m) => m.language_version.clone(),
            None => self.cfg.language_version.clone(),
        }
    }

    /// Reads and parses a CUE file (cached).
    pub(crate) fn parse_file(&self, loc: &Loc<'_>, path: &str) -> Result<Arc<File>, LoadError> {
        let key = match loc.display_root {
            Some(r) => join(r, path),
            None => path.to_owned(),
        };
        if let Some(f) = self.files.borrow().get(&key) {
            return Ok(Arc::clone(f));
        }
        let src = self.read_text(loc.fs, path).map_err(|e| {
            LoadError::new(format!(
                "open {}: {}",
                self.display(loc, path),
                crate::os_err(&e)
            ))
        })?;
        let f = self.parse_src(key.clone(), src, loc.version.clone());
        self.files.borrow_mut().insert(key, Arc::clone(&f));
        Ok(f)
    }

    /// A `.proto` file read as CUE (Go's `protobuf.Extract`), with the imports it names found
    /// through [`LoadConfig::proto_paths`].
    pub(crate) fn parse_proto(&self, loc: &Loc<'_>, path: &str) -> Result<Arc<File>, LoadError> {
        use cuecue_encoding::proto;
        let cfg = proto::Config {
            paths: self.cfg.proto_paths.clone(),
            pkg_name: self.cfg.proto_package.clone().unwrap_or_default(),
            ..Default::default()
        };
        let filename = loc.fs.display_path(path);
        let mut read = |p: &str| {
            if p == filename {
                return self.read_text(loc.fs, path).ok();
            }
            let p = resolve(&self.dir, p)?;
            self.read_text(loc.fs, &p).ok()
        };
        let src = proto::Extractor::new(cfg, &mut read)
            .extract(&filename)
            .map_err(LoadError::new)?;
        Ok(self.parse_src(path.to_owned(), src, loc.version.clone()))
    }

    /// Reads a file, including configured standard input.
    pub(crate) fn read_bytes(&self, fs: &dyn FileSystem, path: &str) -> std::io::Result<Vec<u8>> {
        if path == "-"
            && let Some(src) = self.cfg.stdin_data()
        {
            return Ok(src.to_vec());
        }
        fs.read_bytes(path)
    }

    /// Go applies Unicode BOM detection before decoding nonbinary input.
    pub(crate) fn read_text(&self, fs: &dyn FileSystem, path: &str) -> std::io::Result<String> {
        let bytes = self.read_bytes(fs, path)?;
        let word = match bytes.as_slice() {
            [0xfe, 0xff, ..] => u16::from_be_bytes,
            [0xff, 0xfe, ..] => u16::from_le_bytes,
            _ => {
                let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                return Ok(String::from_utf8_lossy(text).into_owned());
            }
        };
        let (pairs, tail) = bytes[2..].as_chunks::<2>();
        let mut text: String = char::decode_utf16(pairs.iter().copied().map(word))
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        if !tail.is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
        Ok(text)
    }

    pub(crate) fn parse_src(
        &self,
        path: String,
        src: String,
        version: Option<String>,
    ) -> Arc<File> {
        if let Some(f) = self.cache.get(&path, &src, version.as_deref()) {
            return f;
        }
        let f = Arc::new(File::parse_traced(
            path,
            src,
            version,
            self.cfg.parser_trace,
        ));
        self.cache.insert(&f);
        f
    }

    pub(crate) fn should_build(
        &self,
        file: &File,
        loc: &Loc<'_>,
    ) -> Result<(), crate::attr::Exclude> {
        if self.cfg.all_cue_files {
            return Ok(());
        }
        crate::attr::should_build(&file.parsed.ast, &file.src, &mut |t| {
            !loc.external() && self.tag_is_set(t)
        })
    }

    pub(crate) fn tag_is_set(&self, t: &str) -> bool {
        if self.cfg.tags.iter().any(|x| x == t) {
            self.used_tags.borrow_mut().insert(t.to_owned());
            return true;
        }
        false
    }

    #[allow(clippy::unused_self)]
    pub(crate) fn instance(
        &self,
        loc: &Loc<'_>,
        b: Built,
        dir: &str,
        display: &str,
        import_path: &str,
    ) -> Instance {
        Instance {
            import_path: import_path.to_owned(),
            display_path: display.to_owned(),
            package: if b.name.is_empty() {
                "_".into()
            } else {
                b.name
            },
            dir: match loc.display_root {
                Some(r) => join(r, dir),
                None => dir.to_owned(),
            },
            files: b.files.iter().map(|f| (**f).clone()).collect(),
            other_files: b.other_files,
            ignored_files: b
                .ignored
                .into_iter()
                .map(|(display, reason, _)| {
                    let path = if loc.display_root.is_some() {
                        display
                    } else {
                        resolve(&self.dir, &display).unwrap_or(display)
                    };
                    let source = self.files.borrow().get(&path).cloned();
                    (path, reason, source)
                })
                .collect(),
            module: loc.module.clone(),
            language_version: loc.version.clone(),
            ..Instance::empty()
        }
    }

    // ---- imports ----

    /// Loads an import (cached), with cycle detection.
    pub(crate) fn import(&self, path: &str) -> Result<Arc<Instance>, LoadError> {
        self.import_detailed(path).map_err(|e| e.diagnostic)
    }

    fn import_detailed(&self, path: &str) -> Result<Arc<Instance>, FailedImport> {
        if let Some(cached) = self.imports.borrow().get(path) {
            self.used_tags
                .borrow_mut()
                .extend(cached.tags.iter().cloned());
            return cached.result.clone();
        }
        if self.loading.borrow().iter().any(|p| p == path) {
            return Err(FailedImport {
                diagnostic: LoadError::new("package import cycle not allowed"),
                cause: ImportCause::Cycle,
            });
        }
        self.loading.borrow_mut().push(path.to_owned());
        // Keep only this import's transitive tag uses for the next load.
        let outer = self.used_tags.take();
        let result = self.import_uncached(path).map(Arc::new);
        self.loading.borrow_mut().pop();
        let tags = self.used_tags.replace(outer);
        self.used_tags.borrow_mut().extend(tags.iter().cloned());
        self.imports.borrow_mut().insert(
            path.to_owned(),
            CachedImport {
                result: result.clone(),
                tags,
            },
        );
        result
    }

    #[allow(clippy::too_many_lines)] // mirrors Go's importFromModules
    fn locate_import(
        &self,
        path: &str,
        ip: &ImportPath,
    ) -> Result<(Vec<PkgDir>, Option<ResolvedPackage>), LoadError> {
        let unq = ip.unqualified();
        // Go's `isStdlibPackage`: no dot in the first element.
        if !unq
            .split('/')
            .next()
            .is_some_and(|e| e.is_empty() || e.contains('.'))
        {
            return Err(LoadError::new(format!(
                "standard library import path {path:?} cannot be imported as a CUE package"
            )));
        }
        let (Some(root), Some(module)) = (&self.root, &self.module) else {
            // Go validates the path before reporting that there is no module.
            #[cfg(feature = "registry")]
            cuecue_registry::check_import_path(path).map_err(|e| LoadError::new(e.to_string()))?;
            return Err(LoadError::new(
                "imports are unavailable because there is no cue.mod/module.cue file",
            ));
        };
        // `importFromModules` validates the path before any lookup.
        #[cfg(feature = "registry")]
        cuecue_registry::check_import_path(path).map_err(|e| ip.not_found(e.to_string()))?;
        let has_cue = |fs: &dyn FileSystem, d: &str| {
            fs.read_dir(d)
                .is_ok_and(|es| es.iter().any(|e| !e.is_dir && e.name.ends_with(".cue")))
        };
        // Candidate locations: cue.mod/{gen,usr,pkg}, the main module, dependencies.
        // Each candidate: the module as Go's `AmbiguousImportError` names it, the package
        // directory relative to the module root, and the directories to load.
        let mut found: Vec<(String, String, Vec<PkgDir>)> = Vec::new();
        let shown = |root: &str, dir: &str| -> String {
            match dir.strip_prefix(root).map(|d| d.trim_start_matches('/')) {
                Some("") => ".".into(),
                Some(d) => d.into(),
                None => dir.into(),
            }
        };
        let local: Vec<String> = ["gen", "usr", "pkg"]
            .iter()
            .map(|s| join(&join(&join(root, "cue.mod"), s), &ip.path))
            .filter(|d| has_cue(&self.fs, d))
            .collect();
        if !local.is_empty() {
            let dirs = ["gen", "pkg", "usr"]
                .iter()
                .map(|s| {
                    let b = join(&join(root, "cue.mod"), s);
                    (b.clone(), join(&b, &ip.path))
                })
                .collect();
            found.push(("local".into(), shown(root, &local[0]), dirs));
        }
        let mpath = module.path_unversioned();
        let major = module.path.split_once('@').map(|(_, v)| v);
        if (ip.version.is_empty() || major.is_none_or(|m| m == ip.version))
            && (ip.path == mpath || within(&ip.path, mpath))
        {
            let sub = rel(&ip.path, mpath);
            let dir = join(root, sub);
            let nested = {
                let mut d = dir.as_str();
                let mut nested = false;
                while d != root.as_str() && within(d, root) {
                    if self.fs.is_file(&join(&join(d, "cue.mod"), "module.cue")) {
                        nested = true;
                        break;
                    }
                    d = parent(d).unwrap_or("");
                }
                nested
            };
            if !nested && has_cue(&self.fs, &dir) {
                found.push((
                    module.path.clone(),
                    shown(root, &dir),
                    vec![(root.clone(), dir)],
                ));
            }
        }
        let mut external: Option<ResolvedPackage> = None;
        if let Some(r) = self.resolver
            && let Some(p) = r.resolve(path).map_err(|why| ip.not_found(why))?
        {
            // `path@vX.Y.Z` reads as `path@vX vX.Y.Z`.
            let named = match p.module.rsplit_once('@') {
                Some((base, v)) => format!("{base}@{} {v}", v.split('.').next().unwrap_or(v)),
                None => p.module.clone(),
            };
            found.push((named, shown(&p.module_root, &p.dir), Vec::new()));
            external = Some(p);
        }
        if found.len() > 1 {
            let mut s = format!("ambiguous import: found package {unq} in multiple locations:");
            // Go finds modules from the longest candidate module path to the shortest, after
            // `cue.mod/{gen,usr,pkg}`, and reports them in reverse.
            let mut shown: Vec<_> = found.iter().collect();
            shown.sort_by_key(|(m, _, _)| {
                (
                    m != "local",
                    std::cmp::Reverse(m.split('@').next().map_or(0, str::len)),
                )
            });
            shown.reverse();
            for (m, d, _) in shown {
                let _ = write!(s, "\n\t{m} ({d})");
            }
            return Err(ip.not_found(s));
        }
        let Some((_, _, dirs)) = found.pop() else {
            let hint = self.resolver.map_or_default(|r| r.missing_hint(path));
            return Err(ip.not_found(format!("cannot find module providing package {path}{hint}")));
        };
        if ip.qualifier == "_" {
            return Err(ip.not_found(format!(
                "_ is not a valid import path qualifier in {path:?}"
            )));
        }
        Ok((dirs, external))
    }

    fn import_uncached(&self, path: &str) -> Result<Instance, FailedImport> {
        let ip = ImportPath::parse(path);
        // Go's newInstance checks the qualifier even when absDirFromImportPath failed.
        let location = self.locate_import(path, &ip);
        let qualifier_error = match ip.qualifier.as_str() {
            "" => Some(format!(
                "cannot determine package name for {path:?}; set it explicitly with ':'"
            )),
            "_" => Some(format!(
                "_ is not a valid import path qualifier in {path:?}"
            )),
            _ => None,
        };
        if let Some(msg) = qualifier_error {
            let Err(err) = location else {
                return Err(LoadError::new(msg).into());
            };
            // The build instance keeps both errors in discovery order. The CLI
            // prints errors at the same position in message order.
            let messages = vec![err.message_with_context().into_owned(), msg];
            return Err(FailedImport {
                diagnostic: package_errors(&messages, "", None),
                cause: ImportCause::Package(messages),
            });
        }
        let (dirs, external) = location?;
        let mode = Mode::Named(ip.qualifier.clone());
        if let Some(p) = external {
            let ext_fs = p.fs.clone();
            let mut module = ext_fs
                .read_file(&join(&join(&p.module_root, "cue.mod"), "module.cue"))
                .ok()
                .and_then(|src| parse_module(&p.module_root, &src, "module.cue", &self.dir).ok());
            if let Some(m) = &mut module {
                if !p.display_root.is_empty() {
                    m.display_root = Some(join(&p.display_root, &p.module_root));
                }
                m.resolved_module = Some(p.module.clone());
            }
            let loc = Loc {
                fs: &*ext_fs,
                display_root: Some(&p.display_root),
                version: module.as_ref().and_then(|m| m.language_version.clone()),
                module: module.map(Arc::new),
                dep: Some(&p.module),
            };
            let req = Request {
                loc: &loc,
                dirs: vec![(p.module_root.clone(), p.dir.clone())],
                mode,
                ancestors: true,
                rel_dir: p.dir.clone(),
            };
            // Go reads the imports of every CUE file in the directory first
            // (`modimports.AllImports`).
            for e in ext_fs.read_dir(&p.dir).unwrap_or_default() {
                if e.is_dir || !e.name.ends_with(".cue") {
                    continue;
                }
                let f = join(&p.dir, &e.name);
                if let Err(err) = ext_fs.read_file(&f) {
                    let shown = rel(&f, &p.module_root);
                    return Err(ip
                        .not_found(format!(
                            "cannot get imports: open {shown}: {}",
                            crate::error::go_io_error(&err)
                        ))
                        .into());
                }
            }
            let builts = self.import_pkg(&req)?;
            return self.import_instance(&loc, builts, &p.dir, path, &ip);
        }
        let loc = self.main_loc();
        let loc_dir = dirs.first().map_or_default(|d| d.1.clone());
        let req = Request {
            loc: &loc,
            dirs,
            mode,
            ancestors: true,
            rel_dir: self.rel_dir(&loc_dir),
        };
        let builts = self.import_pkg(&req)?;
        self.import_instance(&loc, builts, &loc_dir, path, &ip)
    }

    fn import_instance(
        &self,
        loc: &Loc<'_>,
        builts: Vec<Built>,
        dir: &str,
        path: &str,
        ip: &ImportPath,
    ) -> Result<Instance, FailedImport> {
        let b = builts.into_iter().next().unwrap_or_default();
        if b.files.is_empty() {
            let n = b.excluded();
            let q = &ip.qualifier;
            return Err(ip.not_found(if n > 0 {
                format!(
                    "no files in package directory with package name {q:?} ({n} files were excluded)"
                )
            } else {
                format!("no files in package directory with package name {q:?}")
            }).into());
        }
        let mut inst = self.instance(loc, b, dir, path, path);
        // Go load.importPkg adds a missing major only for resolved dependencies.
        let mut id = ip.unqualified();
        if ip.version.is_empty()
            && let Some((_, version)) = loc.dep.and_then(|m| m.rsplit_once('@'))
        {
            id.push('@');
            id.push_str(version.split('.').next().unwrap_or(version));
        }
        if ip.explicit && ip.qualifier != implied_qualifier(&ip.path) {
            id.push(':');
            id.push_str(&ip.qualifier);
        }
        inst.id = id;
        if let Err(diagnostic) = self.finish_with(loc, &mut inst) {
            return Err(match inst.import_error {
                Some(edge) => FailedImport {
                    diagnostic,
                    cause: ImportCause::Import(edge),
                },
                None => diagnostic.into(),
            });
        }
        Ok(inst)
    }

    // ---- finishing: embeds and imports ----

    pub(crate) fn finish(&self, inst: &mut Instance) -> Result<(), LoadError> {
        let loc = self.main_loc();
        inst.id = self.id(inst);
        let r = self.finish_with(&loc, inst);
        r.map_err(|mut e| {
            if !inst.import_path.is_empty()
                && let Some(edge) = &inst.import_error
                && let Some(root) = self.canonical(inst)
            {
                let path = edge.package_stack(&root);
                if !path.is_empty() {
                    let prefix = format!("{}: ", path.join("."));
                    for (i, msg) in e.messages_mut().enumerate() {
                        if i == 0 || msg.starts_with("import failed") {
                            msg.insert_str(0, &prefix);
                        }
                        if msg.contains("\nimport failed") {
                            *msg =
                                msg.replace("\nimport failed", &format!("\n{prefix}import failed"));
                        }
                    }
                }
            }
            e
        })
    }

    /// Go's `build.Instance.ID()`: the canonical import path, else the import path, else
    /// `_` without a package, else `module:package`.
    fn id(&self, inst: &Instance) -> String {
        if !inst.import_path.is_empty() {
            let Some(mut s) = self.canonical(inst) else {
                return inst.import_path.clone();
            };
            // The package found, written when it differs from the qualifier the path implies
            // (`ImportPath.Canonical`).
            if !inst.import_path.contains(':') && inst.package != "_" {
                let path = s.rsplit_once('@').map_or(s.as_str(), |(p, _)| p);
                if implied_qualifier(path) != inst.package {
                    s.push(':');
                    s.push_str(&inst.package);
                }
            }
            return s;
        }
        if inst.package == "_" {
            return "_".into();
        }
        let m = inst.module.as_ref().map_or("", |m| m.path.as_str());
        format!("{m}:{}", inst.package)
    }

    /// `mod.com/x@v0` for an instance in directory `x` of module `mod.com`.
    #[allow(clippy::many_single_char_names)]
    fn canonical(&self, inst: &Instance) -> Option<String> {
        let m = self.module.as_ref()?;
        let root = self.root.as_deref()?;
        if !within(&inst.dir, root) {
            return None;
        }
        let r = rel(&inst.dir, root);
        let (p, v) = m.path.split_once('@').unwrap_or((&m.path, "v0"));
        let mut s = join(p, r);
        s.push('@');
        s.push_str(v);
        if let Some((_, q)) = inst.import_path.rsplit_once(':') {
            s.push(':');
            s.push_str(q);
        }
        Some(s)
    }

    fn finish_with(&self, loc: &Loc<'_>, inst: &mut Instance) -> Result<(), LoadError> {
        // Go's Runtime.Build completes imports before InjectImplementations
        // evaluates @embed. A failed build never reads the embedded files.
        self.finish_imports(loc, inst)?;
        if self.source_only && loc.module.is_none() {
            return Ok(());
        }
        let mut embeds = Vec::new();
        for (i, f) in inst.files.iter().enumerate() {
            if !self.source_only && !f.parsed.diagnostics.is_empty() {
                continue;
            }
            let sites = match embed::find(&f.parsed.ast, &f.src) {
                Ok(sites) => sites,
                Err(_) if self.source_only => continue,
                Err((m, off)) => return Err(LoadError::at(m, self.pos(loc, f, off))),
            };
            for (attr, spec, target) in sites {
                let fs_path = match loc.display_root {
                    Some(r) => f
                        .path
                        .strip_prefix(r)
                        .map_or(f.path.as_str(), |p| p.trim_start_matches('/')),
                    None => f.path.as_str(),
                };
                let dir = parent(fs_path).unwrap_or("");
                if loc.module.is_none() {
                    // An error of the instance in `cue`, not of the field.
                    return Err(LoadError::new("cannot embed files when not in a module"));
                }
                let value = spec.clone().map_err(LoadError::new).and_then(|s| {
                    if let (None, Some(root)) = (loc.display_root, &self.root)
                        && !within(fs_path, root)
                    {
                        return Err(LoadError::new(
                            "cannot embed files from a file outside of the current module",
                        ));
                    }
                    if self.source_only {
                        self.embed_sources.borrow_mut().resolve(
                            loc.fs,
                            loc.display_root.unwrap_or_default(),
                            dir,
                            &s,
                        )
                    } else {
                        embed::resolve(loc.fs, dir, &s, self.cfg.embed_decoder.as_ref())
                    }
                });
                // The attribute's position, then those of the error (a decoder's).
                let value = value.map_err(|mut e| {
                    if let Some(pos) = self.pos(loc, f, attr.start) {
                        e.last_positions_mut().insert(0, pos);
                    }
                    e
                });
                embeds.push(Embed {
                    file: i,
                    attr,
                    target,
                    pattern: spec.ok().map(|s| s.pattern),
                    value,
                });
            }
        }
        if !self.source_only {
            Self::inject_embeds(inst, &embeds)?;
        }
        inst.embeds = embeds;
        Ok(())
    }

    fn finish_imports(&self, loc: &Loc<'_>, inst: &mut Instance) -> Result<(), LoadError> {
        let mut specs = BTreeMap::new();
        if !self.cfg.skip_imports {
            for f in &inst.files {
                // Go's fileProcessor.add excludes invalid files from the build.
                // Source tools still need their imports for error recovery.
                if !self.source_only && !f.parsed.diagnostics.is_empty() {
                    continue;
                }
                let ast = &f.parsed.ast;
                for spec in &ast[ast.file.imports] {
                    if let Some(p) = go_unquote(spec.path.text(&f.src))
                        && !is_builtin(&p)
                    {
                        specs.entry(p).or_insert((f, spec.span.start));
                    }
                }
            }
        }
        inst.imports.clear();
        inst.import_error = None;
        for (p, (f, offset)) in specs {
            // A dependency's package names its imports by its own default major
            // versions and replaces (Go's `Package.CanonicalImportPath`).
            let canonical = match (loc.dep, self.resolver) {
                (Some(dep), Some(r)) => r.canonical_import(dep, &p).map_err(LoadError::new),
                _ => Ok(p.clone()),
            };
            let resolved = canonical
                .map_err(FailedImport::from)
                .and_then(|c| self.import_detailed(&c));
            if self.source_only {
                match resolved {
                    Ok(i) => inst.imports.push((p, i)),
                    Err(_) => inst.incomplete = true,
                }
                continue;
            }
            let failed = match resolved {
                Ok(i) => {
                    let invalid: Vec<_> = i
                        .files
                        .iter()
                        .filter(|f| !f.parsed.diagnostics.is_empty())
                        .cloned()
                        .collect();
                    let Some(file) = invalid.first() else {
                        inst.imports.push((p, i));
                        continue;
                    };
                    FailedImport {
                        diagnostic: self.syntax_error(loc, file, &file.parsed.diagnostics[0]),
                        cause: ImportCause::Syntax(invalid),
                    }
                }
                Err(failed) => failed,
            };
            let pos = self.pos(loc, f, offset);
            let FailedImport {
                diagnostic: mut e,
                cause,
            } = failed;
            let diagnostic = if let ImportCause::Package(messages) = &cause
                && messages.len() > 1
            {
                package_errors(messages, "import failed: ", pos.as_ref())
            } else {
                let mut at: Vec<ErrorPos> = pos.into_iter().collect();
                e.0.insert_str(0, "import failed: ");
                let positions = e.last_positions_mut();
                for point in positions.drain(..) {
                    if !at.contains(&point) {
                        at.push(point);
                    }
                }
                *positions = at;
                e
            };
            inst.import_error = Some(Arc::new(ImportFailure {
                file: f.clone(),
                offset,
                path: p,
                cause,
            }));
            return Err(diagnostic);
        }
        Ok(())
    }
}

impl Loader<'_> {
    /// Records each embedded value as an [`Injection`] of its file: unified with the field
    /// value, or, for a declaration attribute, embedded in the enclosing struct. Failed embeds
    /// are reported together, like `cue` reports them.
    fn inject_embeds(inst: &mut Instance, embeds: &[Embed]) -> Result<(), LoadError> {
        let mut errs = Vec::new();
        for e in embeds {
            let (at, decl) = e.target.map_or((e.attr.start, true), |t| (t.start, false));
            let files: Vec<(Vec<String>, DataFile)> = match &e.value {
                Err(err) => {
                    let mut err = err.clone();
                    err.0.insert_str(0, "@embed: ");
                    errs.push(err);
                    continue;
                }
                Ok(EmbedValue::File(d)) => vec![(Vec::new(), d.clone())],
                // An empty glob (`allowEmptyGlob`) is an empty struct.
                Ok(EmbedValue::Glob(ms)) if ms.is_empty() => {
                    inst.files[e.file].injections.push(Injection {
                        at,
                        decl,
                        value: Injected::Cue("{}".into()),
                    });
                    continue;
                }
                Ok(EmbedValue::Glob(ms)) => ms
                    .iter()
                    .map(|(m, d)| (vec![m.clone()], d.clone()))
                    .collect(),
            };
            for (labels, file) in files {
                inst.files[e.file].injections.push(Injection {
                    at,
                    decl,
                    value: Injected::Data { labels, file },
                });
            }
        }
        LoadError::join(errs).map_or(Ok(()), Err)
    }
}

impl ImportPath {
    fn not_found(&self, why: impl std::fmt::Display) -> LoadError {
        LoadError::new(format!(
            "cannot find package {:?}: {why}",
            self.unqualified()
        ))
    }
}

fn package_errors(messages: &[String], prefix: &str, pos: Option<&ErrorPos>) -> LoadError {
    let mut errors: Vec<_> = messages
        .iter()
        .map(|m| LoadError::at(format!("{prefix}{m}"), pos.cloned()))
        .collect();
    errors.sort_by(|a, b| a.0.cmp(&b.0));
    LoadError::join(errors).expect("at least one package error")
}

/// Go's `insideCueMod`: `dir` is in a `cue.mod` directory, but not under its `pkg`, `usr` or
/// `gen` (the old way to add dependencies).
fn inside_cue_mod(dir: &str) -> bool {
    let parts: Vec<&str> = dir.split('/').collect();
    parts
        .iter()
        .rposition(|p| *p == "cue.mod")
        .is_some_and(|i| !matches!(parts.get(i + 1), Some(&("pkg" | "usr" | "gen"))))
}

/// Rewrites a root-relative path argument (`./x`, `./x:pkg`, `x/y.cue`) relative to `dir`.
/// `file` says it is a file argument (Go's `filetypes.SplitArgs`); `qualifier:` scopes and
/// stdin (`-`) are kept.
fn from_root(dir: &str, arg: &str, file: bool) -> String {
    let file = file && !arg.starts_with('/') && arg != "-" && !arg.ends_with(':');
    if dir.is_empty() || !(file || crate::path::is_local(arg)) {
        return arg.to_owned();
    }
    let slash = arg.rfind('/').map_or(0, |i| i + 1);
    let (p, qual) = match arg[slash..].rfind(':') {
        Some(i) if !file => arg.split_at(slash + i),
        _ => (arg, ""),
    };
    let Some(target) = resolve("", p) else {
        return arg.to_owned();
    };
    let (d, t): (Vec<&str>, Vec<&str>) = (dir.split('/').collect(), target.split('/').collect());
    let common = d.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out = if common == d.len() {
        ".".to_owned()
    } else {
        vec![".."; d.len() - common].join("/")
    };
    for s in t.iter().skip(common).filter(|s| !s.is_empty()) {
        out.push('/');
        out.push_str(s);
    }
    out + qual
}

/// The nearest directory at or above `dir` holding `cue.mod` (Go's `findModRoot`).
fn find_root(fs: &dyn FileSystem, dir: &str) -> Option<String> {
    let mut d = Some(dir.to_owned());
    while let Some(cur) = d {
        let m = join(&cur, "cue.mod");
        if fs.is_dir(&m) || fs.is_file(&m) {
            return Some(cur);
        }
        let up = parent(&cur).map(str::to_owned);
        if up.as_deref().is_some_and(|u| base(u) == "cue.mod") {
            return None;
        }
        d = up;
    }
    None
}

/// Go's `ast.impliedQualifier`: the last element of `path` if it is a valid identifier other
/// than `_` and not a definition name, else `""`.
fn implied_qualifier(path: &str) -> &str {
    let q = path.rsplit('/').next().unwrap_or(path);
    let letter = |c: char| c.is_ascii_alphabetic() || (!c.is_ascii() && c.is_alphabetic());
    let digit = |c: char| c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric());
    let rest = q.strip_prefix('_').unwrap_or(q);
    let valid = !q.is_empty()
        && !q.starts_with('#')
        && q != "_"
        && (q.starts_with('_') || !rest.chars().next().is_some_and(digit))
        && rest
            .chars()
            .all(|c| letter(c) || digit(c) || c == '_' || c == '$');
    if valid { q } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_relative_args() {
        assert_eq!(from_root("foo", "./foo", false), ".");
        assert_eq!(from_root("foo", "./foo/x.cue", true), "./x.cue");
        assert_eq!(from_root("foo", "_gen.cue", true), "../_gen.cue");
        assert_eq!(from_root("a/b", "./a/c:p", false), "../c:p");
        assert_eq!(from_root("foo", "./foo/...", false), "./...");
        assert_eq!(from_root("foo", "mod.com/x", false), "mod.com/x");
        assert_eq!(from_root("", "./x", false), "./x");
        assert_eq!(from_root("foo", "foo/d.json", true), "./d.json");
        assert_eq!(from_root("foo", "json:", true), "json:");
        assert_eq!(from_root("foo", "-", true), "-");
    }

    #[test]
    fn source_imports_survive_errors_in_dependencies() {
        let fs: crate::MemFs = [
            (
                "cue.mod/module.cue",
                "module: \"mod.com\"\nlanguage: version: \"v0.15.0\"\n",
            ),
            ("a.cue", "package app\nimport \"mod.com/lib\"\na: lib.b\n"),
            (
                "lib/a.cue",
                "package lib\nimport \"mod.com/absent\"\na: absent.a\n",
            ),
            (
                "lib/b.cue",
                "package lib\nimport \"mod.com/sub@v0:sub\"\nb: sub.c\nbroken:\n",
            ),
            ("sub/broken.cue", "package sub\nbroken:\n"),
        ]
        .into_iter()
        .map(|(p, s)| (p.to_owned(), s.to_owned()))
        .collect();
        let cfg = LoadConfig::new("").with_overlay("sub/new.cue", "package sub\nc: 1\n");
        let loader = Loader::with_config(&fs, cfg);
        assert!(loader.load(&[]).is_err());
        let roots = loader.load_sources(&[]).unwrap();
        let lib = roots[0].import("mod.com/lib").unwrap();
        assert!(lib.incomplete);
        assert!(
            lib.files
                .iter()
                .any(|file| file.path == "lib/b.cue" && !file.parsed.diagnostics.is_empty())
        );
        let sub = lib.import("mod.com/sub@v0:sub").unwrap();
        assert_eq!(sub.key(), "sub:sub");
        assert!(sub.files.iter().any(|f| f.path == "sub/new.cue"));
    }

    #[test]
    fn builtins() {
        assert!(is_builtin("strings") && is_builtin("encoding/json") && !is_builtin("a.b/c"));
    }
}
