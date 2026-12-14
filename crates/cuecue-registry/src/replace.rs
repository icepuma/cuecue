//! Module replaces (Go's `modpkgload/replace.go`, `modfile.ParseLocal` and the module part of
//! `cue/load`'s config): `cue.mod/local-module.cue` and its `replaceWith` fields, which point a
//! dependency at a local directory or at another module version.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::cache::ModuleCache;
use crate::error::{Error, Result};
use crate::modfile::{ModFile, parse_raw};
use crate::module::{self, ImportPath, Version};
use crate::semver;

impl ModFile {
    /// Parses `cue.mod/local-module.cue` (Go's `modfile.ParseLocal`): the main module's view of
    /// its dependencies, including module replaces. The result takes its identity from `base`
    /// (the parsed `module.cue`) and its dependencies from the local file; a dependency may
    /// omit a version (or `default`) that `base` gives it.
    pub fn parse_local(data: &[u8], filename: &str, base: &ModFile) -> Result<Self> {
        let err = |reason: String| Error::ModFile {
            file: filename.to_owned(),
            reason,
        };
        let local = parse_raw(data, base.language.as_deref())?;
        let (lq, bq) = (local.qualified_module(), base.qualified_module());
        if !lq.is_empty() && lq != bq {
            return Err(Error::Resolve(format!(
                "module path {lq:?} in {filename} does not match module path {bq:?} in module.cue"
            )));
        }
        let mut deps = local.deps;
        for (mpath, dep) in &mut deps {
            let bdep = base.deps.get(mpath);
            if bdep.is_some_and(|b| b.default) {
                dep.default = true;
            }
            if !dep.version.is_empty() {
                continue;
            }
            if let Some(b) = bdep.filter(|b| !b.version.is_empty()) {
                dep.version.clone_from(&b.version);
                continue;
            }
            if dep.replace_with.is_empty() {
                return Err(Error::Resolve(format!(
                    "dependency {mpath:?} in {filename} has no version and is not present in module.cue"
                )));
            }
        }
        let eff = ModFile {
            module: base.module.clone(),
            language: base.language.clone(),
            source: base.source.clone(),
            custom: base.custom.clone(),
            deps,
        };
        eff.init(false).map_err(err)?;
        Ok(eff)
    }

    /// Whether any dependency has a `replaceWith`.
    pub fn has_replace(&self) -> bool {
        self.deps.values().any(|d| !d.replace_with.is_empty())
    }
}

/// Where a replaced module comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Replacement {
    /// Another module version.
    Module(Version),
    /// A directory, as written (relative paths are against the main module root).
    Dir(String),
}

/// The replacements of a main module (Go's `modpkgload.Replacements`): by original module path
/// (with major version), and from a replacement module's base path back to the original's.
#[derive(Clone, Debug, Default)]
pub(crate) struct Replacements {
    forward: BTreeMap<String, Replacement>,
    reverse: BTreeMap<String, String>,
}

impl Replacements {
    /// `NewReplacements`: the `replaceWith` fields of `mf`, or `None` if there are none.
    pub(crate) fn new(mf: &ModFile) -> std::result::Result<Option<Self>, String> {
        let mut r = Replacements::default();
        for (mpath, dep) in &mf.deps {
            if dep.replace_with.is_empty() {
                continue;
            }
            let mv = Version::new(mpath, &dep.version).map_err(|e| {
                format!(
                    "cannot make version from module {mpath:?}, version {:?}: {e}",
                    dep.version
                )
            })?;
            let repl = resolve_replacement(&dep.replace_with, mf)
                .map_err(|e| format!("invalid replace value for {mpath}: {e}"))?;
            if let Replacement::Module(m) = &repl {
                r.reverse
                    .insert(m.base_path().to_owned(), mv.base_path().to_owned());
            }
            r.forward.insert(mv.path().to_owned(), repl);
        }
        Ok((!r.forward.is_empty()).then_some(r))
    }

    /// The replacement of a module path with major version (`example.com/foo@v1`).
    pub(crate) fn lookup(&self, module_path: &str) -> Option<&Replacement> {
        self.forward.get(module_path)
    }

    /// Every replacement, by original module path.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Replacement)> {
        self.forward.iter()
    }

    /// `CanonicalImportPath`: an import path under a replacement module's namespace, rewritten
    /// to the original module's (canonical form); other paths unchanged.
    pub(crate) fn canonical_import_path(&self, import_path: &str) -> String {
        let mut parts = ImportPath::parse(import_path);
        let mut p = parts.path.as_str();
        loop {
            if let Some(orig) = self.reverse.get(p) {
                parts.path = format!("{orig}{}", &parts.path[p.len()..]);
                return parts.canonical().to_string();
            }
            match p.rfind('/') {
                Some(i) => p = &p[..i],
                None => return import_path.to_owned(),
            }
        }
    }
}

/// `resolveReplacement`: a `replaceWith` value as a [`Replacement`]; a module target takes its
/// version from its own entry in `mf` (or a full version in the value).
fn resolve_replacement(s: &str, mf: &ModFile) -> std::result::Result<Replacement, String> {
    let (base, vers) = match replace_target(s)? {
        Target::Dir => return Ok(Replacement::Dir(s.to_owned())),
        Target::Module { base, version } => (base, version),
    };
    let mut major = semver::major(&vers).to_owned();
    if major.is_empty() {
        major = mf
            .default_major_versions()
            .get(&base)
            .cloned()
            .unwrap_or_default();
        if major.is_empty() {
            return Err(format!(
                "replacement {s:?} has no major version and no default major version is set for it"
            ));
        }
    }
    let mut vers = if semver::canonical(&vers) == vers {
        vers
    } else {
        String::new()
    };
    let target = format!("{base}@{major}");
    if let Some(dep) = mf.deps.get(&target).filter(|d| !d.version.is_empty()) {
        vers.clone_from(&dep.version);
    }
    if vers.is_empty() {
        return Err(format!(
            "replacement target {target:?} must be listed as a dependency with a version"
        ));
    }
    Version::new(&target, &vers)
        .map(Replacement::Module)
        .map_err(|e| e.to_string())
}

/// What a `replaceWith` value names.
pub(crate) enum Target {
    Dir,
    /// A module base path and a version that may be empty, a major version or a full version.
    Module {
        base: String,
        version: String,
    },
}

/// `ReplaceTarget`.
pub(crate) fn replace_target(s: &str) -> std::result::Result<Target, String> {
    if is_directory_path(s) {
        return Ok(Target::Dir);
    }
    match s.split_once('@').filter(|(_, v)| !v.is_empty()) {
        None => {
            module::check_path_without_version(s)
                .map_err(|e| format!("invalid replacement module path {s:?}: {e}"))?;
            Ok(Target::Module {
                base: s.to_owned(),
                version: String::new(),
            })
        }
        Some((base, vers)) => {
            if semver::major(vers) != vers && semver::canonical(vers) != vers {
                return Err(format!("invalid version {vers:?} in replacement {s:?}"));
            }
            Ok(Target::Module {
                base: base.to_owned(),
                version: vers.to_owned(),
            })
        }
    }
}

/// Checks a `replaceWith` value: a directory, or a module path with an optional major or full
/// version (Go's `ReplaceTarget`).
pub fn check_replacement(s: &str) -> std::result::Result<(), String> {
    replace_target(s).map(|_| ())
}

/// `isReplaceDirectoryPath`: starts with `.` or `/`, or with a Windows volume name.
fn is_directory_path(s: &str) -> bool {
    let b = s.as_bytes();
    s.starts_with(['.', '/'])
        || (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
        || s.starts_with("\\\\")
}

/// The main module as `cue` loads it (the module part of Go's `cue/load` config):
/// `cue.mod/module.cue`, overlaid by `cue.mod/local-module.cue` when present, with its module
/// replaces.
#[derive(Clone, Debug)]
pub struct MainModule {
    root: PathBuf,
    base: ModFile,
    file: ModFile,
    local: bool,
    replacements: Option<Replacements>,
}

impl MainModule {
    /// Sets up the main module rooted at `root` from its parsed `module.cue`.
    pub fn load(root: &Path, base: ModFile) -> Result<Self> {
        Self::load_with_overlay(root, base, None)
    }

    /// Use the open editor buffer for `cue.mod/local-module.cue` when supplied.
    /// Both sources follow the same replacement and module path checks.
    pub fn load_with_overlay(
        root: &Path,
        base: ModFile,
        local_source: Option<&[u8]>,
    ) -> Result<Self> {
        // The replaceWith field belongs in local-module.cue, so published modules never
        // carry one.
        if let Some((mpath, _)) = base.deps.iter().find(|(_, d)| !d.replace_with.is_empty()) {
            return Err(Error::Resolve(format!(
                "module replace for {mpath:?} is not allowed in module.cue; move it to cue.mod/local-module.cue"
            )));
        }
        let local_file = root.join("cue.mod").join("local-module.cue");
        let source = local_source.map_or_else(
            || std::fs::read(&local_file).map(std::borrow::Cow::Owned),
            |src| Ok(std::borrow::Cow::Borrowed(src)),
        );
        let (file, local) = match source {
            Ok(data) => (
                ModFile::parse_local(&data, &local_file.display().to_string(), &base)?,
                true,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (base.clone(), false),
            Err(e) => return Err(Error::io(local_file, e)),
        };
        let replacements = Replacements::new(&file).map_err(Error::Resolve)?;
        let main = MainModule {
            root: root.to_owned(),
            base,
            file,
            local,
            replacements,
        };
        for (replaced, r) in main.replacements.iter().flat_map(Replacements::iter) {
            let Replacement::Dir(dir) = r else { continue };
            // `checkReplaceDirModulePath`; an unreadable module file is reported on use.
            let got = std::fs::read(main.replace_dir(dir).join("cue.mod").join("module.cue"))
                .ok()
                .and_then(|d| ModFile::parse_non_strict(&d, "module.cue").ok())
                .map_or_default(|mf| mf.qualified_module());
            if !got.is_empty() && got != *replaced {
                return Err(Error::Resolve(format!(
                    "replacement directory {dir} has module path {got:?}, want {replaced:?}"
                )));
            }
        }
        Ok(main)
    }

    /// The main module with the effective module file `file` (a view of `base` with module
    /// replaces), as `cue mod tidy` resolves it.
    pub(crate) fn with_file(root: &Path, base: ModFile, file: ModFile) -> Result<Self> {
        let replacements = Replacements::new(&file).map_err(Error::Resolve)?;
        Ok(MainModule {
            root: root.to_owned(),
            base,
            file,
            local: true,
            replacements,
        })
    }

    /// A module as its published `module.cue` describes it, without
    /// `cue.mod/local-module.cue` (a module loaded from the registry as the main module).
    pub fn published(root: &Path, file: ModFile) -> Result<Self> {
        Self::with_file(root, file.clone(), file)
    }

    /// The module root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The effective module file: `local-module.cue`'s dependencies when present.
    pub fn file(&self) -> &ModFile {
        &self.file
    }

    pub(crate) fn replacements(&self) -> Option<&Replacements> {
        self.replacements.as_ref()
    }

    /// `replacingRegistry.Fetch`: the root of module `m`, from its replacement if it has one,
    /// and whether that is a local directory.
    pub(crate) fn fetch(&self, cache: &ModuleCache, m: &Version) -> Result<(PathBuf, bool)> {
        match self.replacements.as_ref().and_then(|r| r.lookup(m.path())) {
            None => Ok((cache.fetch(m)?, false)),
            Some(Replacement::Module(r)) => Ok((cache.fetch(r)?, false)),
            Some(Replacement::Dir(d)) => Ok((self.replace_dir(d), true)),
        }
    }

    /// `replacingRegistry.ModFile`: the module file of `m`, from its replacement if it has one.
    pub(crate) fn mod_file(&self, cache: &ModuleCache, m: &Version) -> Result<Arc<ModFile>> {
        match self.replacements.as_ref().and_then(|r| r.lookup(m.path())) {
            None => cache.mod_file(m),
            Some(Replacement::Module(r)) => cache.mod_file(r),
            Some(Replacement::Dir(d)) => {
                let fail = |e: String| Error::Resolve(format!("replacement directory {d:?}: {e}"));
                let path = self.replace_dir(d).join("cue.mod").join("module.cue");
                let data = std::fs::read(&path)
                    .map_err(|e| fail(format!("open {}: {e}", path.display())))?;
                let name = format!("{d}/cue.mod/module.cue");
                ModFile::parse_non_strict(&data, &name)
                    .map(Arc::new)
                    .map_err(|e| fail(e.to_string()))
            }
        }
    }

    /// `absReplaceDir`: a replacement directory, against the module root if relative.
    pub(crate) fn replace_dir(&self, dir: &str) -> PathBuf {
        self.root.join(dir)
    }

    /// `localModuleHint`: when `local-module.cue` drops a dependency that `module.cue` declares
    /// and the import needs, a parenthesized hint to run `cue mod tidy`; else `""`.
    pub fn missing_hint(&self, import_path: &str) -> String {
        if !self.local {
            return String::new();
        }
        let Some(mv) = self.base.module_for_import(import_path) else {
            return String::new();
        };
        if self.file.module_for_import(import_path).is_some() {
            return String::new();
        }
        format!(
            " (module {} is declared in cue.mod/module.cue but missing from cue.mod/local-module.cue; try running \"cue mod tidy\")",
            mv.path()
        )
    }
}
