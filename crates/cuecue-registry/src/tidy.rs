//! `cue mod tidy` and `cue mod get` as library functions (Go's `internal/mod/modload`,
//! `modpkgload` and `modimports`). They return the new module file; writing it
//! (`ModFile::format`) is up to the caller.
//!
//! Module replaces (`cue.mod/local-module.cue`) are tidied as a second view ([`views`]).

use crate::cache::ModuleCache;
use crate::error::{Error, Result};
use crate::modfile::ModFile;
use crate::module::{self, ImportPath, Version, is_stdlib_package};
use crate::mvs::{DefaultStatus, Graph, ModFiles as _, Replacing, Requirements, ancestors};
use crate::registry::latest_version;
use crate::replace::{MainModule, Replacement, Replacements};
use crate::semver;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

mod files;
mod views;
use files::{all_module_imports, package_files, should_include};
pub use views::{Tidied, check_tidy, tidy};

/// `cue mod get`: updates dependencies to the given versions (`path@v1.2.3`, `path@v1`,
/// `path@v1.2`, `path@latest`, `path@v1.2.latest`, or bare `path` for latest), then re-runs
/// version selection over all dependencies.
pub fn get(cache: &ModuleCache, module_root: &Path, versions: &[&str]) -> Result<ModFile> {
    let mf = read_module_file(module_root)?;
    let main = Version::new(&mf.qualified_module(), "")?;
    let rs = Requirements::new(main.clone(), mf.dep_versions(), mf.default_major_versions());
    let mut wanted: Vec<Version> = Vec::new();
    for v in versions {
        let mv = match Version::parse(v) {
            Ok(mv) => mv,
            Err(_) => resolve_module_version(cache, Some(&rs), v)?,
        };
        if mv.path() == main.path() {
            return Err(Error::Resolve(
                "cannot update version of main module".into(),
            ));
        }
        wanted.push(mv);
    }
    let mut by_path: BTreeMap<String, Version> = BTreeMap::new();
    for v in &wanted {
        if let Some(old) = by_path.get(v.path())
            && old.version() != v.version()
        {
            return Err(Error::Resolve(format!(
                "conflicting version update requirements {old} vs {v}"
            )));
        }
        by_path.insert(v.path().to_owned(), v.clone());
    }
    // Roots being updated whose current version does not exist would break the graph.
    let roots: Vec<Version> = rs
        .roots()
        .iter()
        .filter(|v| {
            !by_path.contains_key(v.path()) || !cache.mod_file(v).is_err_and(|e| e.is_not_found())
        })
        .cloned()
        .collect();
    let rs = Requirements::new(main.clone(), roots, mf.default_major_versions());
    let g = rs
        .graph(cache)
        .map_err(|e| Error::Resolve(format!("cannot determine module graph: {e}")))?;
    let mut new_versions: Vec<Version> = Vec::new();
    let mut rest = by_path.clone();
    for v in g.build_list().into_iter().skip(1) {
        new_versions.push(rest.remove(v.path()).unwrap_or(v));
    }
    new_versions.extend(rest.into_values());
    let rs = Requirements::new(main.clone(), new_versions, mf.default_major_versions());
    let g = rs
        .graph(cache)
        .map_err(|e| Error::Resolve(format!("cannot determine new module graph: {e}")))?;
    for v in &wanted {
        let actual = g.selected(v.path());
        if actual != v.version() {
            return Err(Error::Resolve(format!(
                "other requirements prevent changing module {} to version {} (actual selected version: {actual})",
                v.path(),
                v.version()
            )));
        }
    }
    let rs = Requirements::new(
        main,
        g.build_list().into_iter().skip(1).collect(),
        mf.default_major_versions(),
    );
    let defaults = rs.default_major_versions().clone();
    Ok(views::from_requirements(
        &mf,
        &rs,
        &BTreeMap::new(),
        &defaults,
        None,
    ))
}

/// `resolveModuleVersion`: a query like `foo.com/bar@v1.2` to a concrete version.
fn resolve_module_version(
    cache: &ModuleCache,
    rs: Option<&Requirements>,
    v: &str,
) -> Result<Version> {
    query_module_version(cache, rs, v)?.map_err(Error::Resolve)
}

/// [`resolve_module_version`], with Go's `errNoVersionsFound` as `Ok(Err(message))`.
fn query_module_version(
    cache: &ModuleCache,
    rs: Option<&Requirements>,
    v: &str,
) -> Result<std::result::Result<Version, String>> {
    if let Ok(mv) = Version::parse(v) {
        return Ok(Ok(mv));
    }
    let none = |m: String| format!("no versions found {m}");
    let (mpath, mut vers) = if let Some((p, q)) = v.split_once('@') {
        (p, q.to_owned())
    } else {
        let explicit = rs.and_then(|rs| match rs.default_major_version(v) {
            (m, DefaultStatus::Explicit) => Some(m.to_owned()),
            _ => None,
        });
        (v, explicit.unwrap_or_else(|| "latest".into()))
    };
    if module::check_path_without_version(mpath).is_err() {
        return Ok(Err(none(format!("(invalid module path in {v:?})"))));
    }
    let prefix = if vers == "latest" {
        String::new()
    } else if let Some(p) = vers.strip_suffix(".latest") {
        if !semver::is_valid(p) {
            return Err(Error::Resolve(format!(
                "invalid version specified {vers:?}"
            )));
        }
        if semver::canonical(p) == p {
            return Err(Error::Resolve(format!(
                "cannot use .latest on canonical version {vers:?}"
            )));
        }
        format!("{p}.")
    } else {
        if !semver::is_valid(&vers) {
            return Err(Error::Resolve(format!(
                "{v:?} does not specify a valid semantic version"
            )));
        }
        if !semver::build(&vers).is_empty() {
            return Err(Error::Resolve(format!(
                "build version suffixes not supported ({v})"
            )));
        }
        vers.push('.');
        vers
    };
    let all = cache.module_versions(mpath)?;
    let possible: Vec<String> = all.into_iter().filter(|x| x.starts_with(&prefix)).collect();
    let Some(chosen) = latest_version(&possible) else {
        return Ok(Err(none(format!("for module {v}"))));
    };
    Version::new(mpath, chosen).map(Ok)
}

/// `modload.ResolveAbsolutePackage`: the module providing package `p`, a package path with a
/// version query (`foo.com/bar@v1.2.3`, `@v1.latest`, `@latest`), and the module's root.
/// The module cache is tried first for a canonical version.
pub fn resolve_absolute_package(cache: &ModuleCache, p: &str) -> Result<(Version, PathBuf)> {
    if p.starts_with('/') || Path::new(p).is_absolute() {
        return Err(Error::Resolve(format!("{p:?} is not a package path")));
    }
    let ip = ImportPath::parse(p);
    let mut bare = ip.clone();
    bare.version.clear();
    module::check_import_path(&bare.to_string())?;
    // `Ok(None)`: no module provides the package (Go's `ImportMissingError`).
    let try_resolve = |from_cache: bool| -> Result<Option<(Version, PathBuf)>> {
        let mut locs: Vec<(Version, PathBuf, PathBuf)> = Vec::new();
        for prefix in ancestors(&ip.path) {
            let Ok(mv) = query_module_version(cache, None, &format!("{prefix}@{}", ip.version))?
            else {
                continue;
            };
            let fetched = if from_cache {
                cache.fetch_from_cache(&mv)
            } else {
                cache.fetch(&mv).map(Some)
            };
            let root = match fetched {
                Ok(Some(root)) => root,
                Ok(None) => continue,
                Err(e) if e.is_not_found() => continue,
                Err(e) => {
                    return Err(Error::Resolve(crate::mvs::wrap_module_error(
                        "cannot fetch",
                        &mv,
                        &e,
                    )));
                }
            };
            let dir = if prefix == ip.path {
                root.clone()
            } else {
                root.join(&ip.path[prefix.len() + 1..])
            };
            if has_cue_files(&dir) {
                locs.push((mv, root, dir));
            }
        }
        match locs.len() {
            1 => {
                let (mv, root, _) = locs.remove(0);
                Ok(Some((mv, root)))
            }
            0 => Ok(None),
            _ => Err(Error::Resolve(crate::mvs::ambiguous_import(
                p,
                locs.iter()
                    .map(|(m, root, d)| (m.path(), m.version(), root.as_path(), d.as_path())),
            ))),
        }
    };
    if !ip.version.is_empty()
        && semver::canonical(&ip.version) == ip.version
        && let Some(found) = try_resolve(true)?
    {
        return Ok(found);
    }
    try_resolve(false)?
        .ok_or_else(|| Error::Resolve(format!("cannot find module providing package {p}")))
}

fn read_module_file(root: &Path) -> Result<ModFile> {
    let path = root.join("cue.mod/module.cue");
    let data =
        fs::read(&path).map_err(|e| Error::Resolve(format!("cannot read cue.mod file: {e}")))?;
    ModFile::parse_non_strict(&data, "cue.mod/module.cue")
}

// ---- package loading ----

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ModRef {
    Main,
    /// `cue.mod/{gen,usr,pkg}` of the main module.
    Local,
    Dep(Version),
}

#[derive(Debug)]
enum PkgErr {
    Missing,
    Other(String),
}

#[derive(Debug)]
struct Pkg {
    path: String,
    module: Option<ModRef>,
    err: Option<PkgErr>,
}

struct Loader<'a> {
    cache: &'a ModuleCache,
    main: Version,
    main_dir: PathBuf,
    /// The main module with its module replaces, for the main-module view.
    repl: Option<MainModule>,
}

/// One load pass over fixed requirements.
struct Pass<'a, 'b> {
    ld: &'b Loader<'a>,
    rs: &'b Requirements,
    graph: OnceCell<std::result::Result<Graph, String>>,
}

impl Loader<'_> {
    /// Module files with replaces applied (Go's `replacingRegistry`).
    fn files(&self) -> Replacing<'_> {
        Replacing::new(self.cache, self.repl.as_ref())
    }

    fn tidy_once(
        &self,
        roots: &[String],
        mut rs: Requirements,
        check: bool,
    ) -> Result<Requirements> {
        let pkgs = loop {
            let pkgs = Pass {
                ld: self,
                rs: &rs,
                graph: OnceCell::new(),
            }
            .load(roots)?;
            if check {
                if let Some(p) = pkgs.iter().find(|p| p.err.is_some()) {
                    return Err(match &p.err {
                        Some(PkgErr::Missing) => Error::NotTidy {
                            reason: Some(format!(
                                "missing dependency providing package {}",
                                p.path
                            )),
                        },
                        Some(PkgErr::Other(m)) => Error::Resolve(m.clone()),
                        None => unreachable_none(),
                    });
                }
                break pkgs;
            }
            let (added, defaults) = self.resolve_missing(&pkgs, &rs)?;
            if defaults != *rs.default_major_versions() {
                rs = rs.with_defaults(defaults);
            }
            if added.is_empty() {
                break pkgs;
            }
            let old = rs.roots().to_vec();
            rs = self.update_roots(&rs, &pkgs, &added)?;
            if rs.roots() == old {
                return Err(Error::Resolve(format!(
                    "adding {added:?} to the module graph had no effect"
                )));
            }
        };
        for p in &pkgs {
            match &p.err {
                Some(PkgErr::Missing) => {
                    return Err(Error::Resolve(format!(
                        "failed to resolve {:?}: cannot find module providing package {}",
                        p.path, p.path
                    )));
                }
                Some(PkgErr::Other(m)) => {
                    return Err(Error::Resolve(format!(
                        "failed to resolve {:?}: {m}",
                        p.path
                    )));
                }
                None => {}
            }
        }
        // tidyRoots: exactly the modules that provide packages.
        let mut roots: Vec<Version> = Vec::new();
        for p in &pkgs {
            if let Some(ModRef::Dep(v)) = &p.module
                && !roots.iter().any(|r| r.path() == v.path())
            {
                roots.push(v.clone());
            }
        }
        // A module-version replacement target is reached only through the replacement, so it
        // never provides a package itself; keep it as a root at its selected version.
        for (_, r) in self
            .repl
            .iter()
            .filter_map(MainModule::replacements)
            .flat_map(Replacements::iter)
        {
            let Replacement::Module(target) = r else {
                continue;
            };
            if roots.iter().any(|v| v.path() == target.path()) {
                continue;
            }
            if let Some(v) = rs
                .root_selected(target.path())
                .filter(|v| !v.is_empty() && *v != "none")
            {
                roots.push(Version::new(target.path(), v)?);
            }
        }
        let tidy = Requirements::new(
            self.main.clone(),
            roots,
            rs.default_major_versions().clone(),
        );
        tidy.graph(&self.files())
            .map_err(|e| Error::Resolve(format!("cannot tidy requirements: {e}")))?;
        Ok(tidy)
    }

    /// `resolveMissingImports`: for each missing package, the latest version of every module
    /// path prefix that exists in the registry.
    fn resolve_missing(
        &self,
        pkgs: &[Pkg],
        rs: &Requirements,
    ) -> Result<(Vec<Version>, BTreeMap<String, String>)> {
        let mut added: Vec<Version> = Vec::new();
        let mut defaults = rs.default_major_versions().clone();
        for p in pkgs
            .iter()
            .filter(|p| matches!(p.err, Some(PkgErr::Missing)))
        {
            if is_stdlib_package(&p.path) {
                continue;
            }
            let ip = ImportPath::parse(&p.path);
            for prefix in ancestors(&ip.path) {
                let major = if ip.version.is_empty() {
                    match rs.default_major_version(prefix) {
                        (_, DefaultStatus::Ambiguous) => continue,
                        (m, _) => m.to_owned(),
                    }
                } else {
                    ip.version.clone()
                };
                let mpath = if major.is_empty() {
                    prefix.to_owned()
                } else {
                    format!("{prefix}@{major}")
                };
                if !major.is_empty() && rs.root_selected(&mpath).is_some() {
                    continue;
                }
                let versions = self.cache.module_versions(&mpath)?;
                if let Some(v) = latest_version(&versions) {
                    let mv = Version::new(prefix, v)?;
                    if ip.version.is_empty() {
                        defaults.insert(mv.base_path().to_owned(), semver::major(v).to_owned());
                    }
                    if !added.contains(&mv) {
                        added.push(mv);
                    }
                }
            }
        }
        added.sort_by(Version::compare);
        Ok((added, defaults))
    }

    fn update_roots(
        &self,
        rs: &Requirements,
        pkgs: &[Pkg],
        add: &[Version],
    ) -> Result<Requirements> {
        let mut roots = rs.roots().to_vec();
        for p in pkgs {
            if let Some(ModRef::Dep(v)) = &p.module
                && rs.root_selected(v.path()).is_none()
            {
                roots.push(v.clone());
            }
        }
        for m in add {
            if rs
                .root_selected(m.path())
                .is_none_or(|v| semver::compare(v, m.version()).is_lt())
            {
                roots.push(m.clone());
            }
        }
        loop {
            let rs2 = Requirements::new(
                self.main.clone(),
                roots,
                rs.default_major_versions().clone(),
            );
            let g = rs2.graph(&self.files())?;
            let mut next: Vec<Version> = Vec::new();
            let mut upgraded = false;
            for m in rs2.roots() {
                if next.iter().any(|n| n.path() == m.path()) {
                    continue;
                }
                let v = g.selected(m.path());
                upgraded |= v != m.version();
                next.push(Version::new(m.path(), v)?);
            }
            if !upgraded {
                return Ok(Requirements::new(
                    self.main.clone(),
                    next,
                    rs.default_major_versions().clone(),
                ));
            }
            roots = next;
        }
    }
}

fn unreachable_none() -> Error {
    Error::Resolve("internal error: package without error".into())
}

impl Pass<'_, '_> {
    fn load(&self, roots: &[String]) -> Result<Vec<Pkg>> {
        let mut pkgs: Vec<Pkg> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut queue: Vec<String> = roots.to_vec();
        let mut i = 0;
        while i < queue.len() {
            let path = queue[i].clone();
            i += 1;
            if !seen.insert(path.clone()) {
                continue;
            }
            if is_stdlib_package(&path) {
                continue;
            }
            let (pkg, imports) = self.load_pkg(&path)?;
            pkgs.push(pkg);
            queue.extend(imports);
        }
        Ok(pkgs)
    }

    fn graph(&self) -> std::result::Result<&Graph, String> {
        self.graph
            .get_or_init(|| self.rs.graph(&self.ld.files()).map_err(|e| e.to_string()))
            .as_ref()
            .map_err(Clone::clone)
    }

    fn load_pkg(&self, path: &str) -> Result<(Pkg, Vec<String>)> {
        let fail = |err| {
            Ok((
                Pkg {
                    path: path.to_owned(),
                    module: None,
                    err: Some(err),
                },
                Vec::new(),
            ))
        };
        let (m, dirs) = match self.import_from_modules(path, &|prefix| {
            self.rs.default_major_version(prefix).0.to_owned()
        }) {
            Ok(x) => x,
            Err(e) => return fail(e),
        };
        let ip = ImportPath::parse(path);
        match ip.qualifier.as_str() {
            "" => {
                return Ok((
                    Pkg {
                        path: path.to_owned(),
                        module: Some(m),
                        err: None,
                    },
                    Vec::new(),
                ));
            }
            "_" => {
                return fail(PkgErr::Other(format!(
                    "_ is not a valid import path qualifier in {path:?}"
                )));
            }
            _ => {}
        }
        let external = m != ModRef::Main;
        let mut imports = BTreeSet::new();
        let (mut found, mut excluded) = (false, 0);
        for dir in &dirs {
            for f in package_files(dir, &ip.qualifier) {
                if !should_include(&f, external) {
                    excluded += 1;
                    continue;
                }
                found = true;
                imports.extend(f.imports);
            }
        }
        if !found {
            let extra = if excluded > 0 {
                format!(" ({excluded} files were excluded)")
            } else {
                String::new()
            };
            return fail(PkgErr::Other(format!(
                "no files in package directory with package name {:?}{extra}",
                ip.qualifier
            )));
        }
        // A package served through a module replacement refers to the replacement module's
        // own namespace by the original module's (`CanonicalImportPath`).
        let repls = match &m {
            ModRef::Dep(v) => self
                .ld
                .repl
                .as_ref()
                .and_then(MainModule::replacements)
                .filter(|r| r.lookup(v.path()).is_some()),
            _ => None,
        };
        let mut out = Vec::new();
        // An error resolving an import other than a missing package fails this package, but
        // its imports still load.
        let mut err = None;
        for imp in imports {
            let imp = repls.map_or(imp.clone(), |r| r.canonical_import_path(&imp));
            let mut ip = ImportPath::parse(&imp);
            if let ModRef::Dep(dep) = &m
                && ip.version.is_empty()
                && !is_stdlib_package(&imp)
            {
                let dd = |prefix: &str| self.dependency_default(dep, prefix);
                match self.import_from_modules(&imp, &dd) {
                    Ok((ModRef::Dep(found), _)) => {
                        semver::major(found.version()).clone_into(&mut ip.version);
                        out.push(ip.canonical().to_string());
                        continue;
                    }
                    Err(e @ PkgErr::Other(_)) => err = Some(e),
                    _ => {}
                }
            }
            out.push(imp);
        }
        Ok((
            Pkg {
                path: path.to_owned(),
                module: Some(m),
                err,
            },
            out,
        ))
    }

    /// `DependencyDefaultMajorVersion`: the default major version as seen from a dependency.
    fn dependency_default(&self, dep: &Version, prefix: &str) -> String {
        let Ok(mf) = self.ld.files().mod_file(dep) else {
            return String::new();
        };
        if let Some(v) = mf.default_major_versions().get(prefix) {
            return v.clone();
        }
        let deps = mf.dep_versions();
        let majors: BTreeSet<&str> = deps
            .iter()
            .filter(|r| r.base_path() == prefix)
            .map(|r| semver::major(r.version()))
            .collect();
        if majors.len() == 1 {
            majors.first().map_or(String::new(), |m| (*m).to_owned())
        } else {
            String::new()
        }
    }

    /// `importFromModules`: which module provides a package, and its directories.
    fn import_from_modules(
        &self,
        path: &str,
        default_major: &dyn Fn(&str) -> String,
    ) -> std::result::Result<(ModRef, Vec<PathBuf>), PkgErr> {
        let ip = ImportPath::parse(path);
        if Path::new(&ip.path).is_absolute() || ip.path.starts_with('/') {
            return Err(PkgErr::Other(format!("{path:?} is not a package path")));
        }
        module::check_import_path(path).map_err(|e| PkgErr::Other(e.to_string()))?;
        let mut locs: Vec<(ModRef, PathBuf, Vec<PathBuf>)> = Vec::new();
        let local: Vec<PathBuf> = ["cue.mod/gen", "cue.mod/usr", "cue.mod/pkg"]
            .iter()
            .map(|d| self.ld.main_dir.join(d).join(&ip.path))
            .filter(|d| has_cue_files(d))
            .collect();
        if !local.is_empty() {
            locs.push((ModRef::Local, self.ld.main_dir.clone(), local));
        }
        let mut use_graph = false;
        loop {
            for prefix in ancestors(&ip.path) {
                let major = if ip.version.is_empty() {
                    default_major(prefix)
                } else {
                    ip.version.clone()
                };
                if major.is_empty() {
                    continue;
                }
                let mpath = format!("{prefix}@{major}");
                let v = if use_graph {
                    self.graph()
                        .map_err(PkgErr::Other)?
                        .selected(&mpath)
                        .to_owned()
                } else {
                    match self.rs.root_selected(&mpath) {
                        Some(v) => v.to_owned(),
                        None => continue,
                    }
                };
                if v == "none" {
                    continue;
                }
                let (m, root, is_local) = if mpath == self.ld.main.path() {
                    (ModRef::Main, self.ld.main_dir.clone(), true)
                } else {
                    let Ok(mv) = Version::new(&mpath, &v) else {
                        continue;
                    };
                    let fetched = match &self.ld.repl {
                        Some(mm) => mm.fetch(self.ld.cache, &mv),
                        None => self.ld.cache.fetch(&mv).map(|r| (r, false)),
                    };
                    let (root, is_local) = fetched.map_err(|e| {
                        PkgErr::Other(crate::mvs::wrap_module_error("cannot fetch", &mv, &e))
                    })?;
                    (ModRef::Dep(mv), root, is_local)
                };
                let dir = if prefix == ip.path {
                    root.clone()
                } else {
                    root.join(&ip.path[prefix.len() + 1..])
                };
                if is_local && nested_module_between(&root, &dir) {
                    continue;
                }
                if has_cue_files(&dir) {
                    locs.push((m, root, vec![dir]));
                }
            }
            match locs.len() {
                1 => {
                    let (m, _, dirs) = locs.remove(0);
                    return Ok((m, dirs));
                }
                0 if use_graph => return Err(PkgErr::Missing),
                0 => {
                    // Go loads the whole graph before the second pass, whatever it needs.
                    self.graph().map_err(PkgErr::Other)?;
                    use_graph = true;
                }
                _ => {
                    // Found longest module path first; reported shortest first.
                    locs.reverse();
                    let main = self.ld.main.path();
                    return Err(PkgErr::Other(crate::mvs::ambiguous_import(
                        path,
                        locs.iter().map(|(m, root, d)| {
                            let (p, v) = match m {
                                ModRef::Main => (main, ""),
                                ModRef::Local => ("local", ""),
                                ModRef::Dep(v) => (v.path(), v.version()),
                            };
                            (p, v, root.as_path(), d[0].as_path())
                        }),
                    )));
                }
            }
        }
    }
}

pub(crate) fn nested_module_between(root: &Path, dir: &Path) -> bool {
    let mut d = dir;
    while d != root {
        if d.join("cue.mod/module.cue").exists() {
            return true;
        }
        match d.parent() {
            Some(p) => d = p,
            None => break,
        }
    }
    false
}

/// Whether `dir` directly contains a regular `.cue` file (symlinks followed).
pub(crate) fn has_cue_files(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_name().to_string_lossy().ends_with(".cue")
                && fs::metadata(e.path()).is_ok_and(|m| m.is_file())
        })
    })
}
