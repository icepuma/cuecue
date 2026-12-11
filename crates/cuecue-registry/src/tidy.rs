//! `cue mod tidy` and `cue mod get` as library functions (Go's `internal/mod/modload`,
//! `modpkgload` and `modimports`). They return the new module file; writing it
//! (`ModFile::format`) is up to the caller.
//!
//! Not supported yet: `replaceWith` and `cue.mod/local-module.cue` (an error is returned).

use crate::cache::ModuleCache;
use crate::error::{Error, Result};
use crate::modfile::{Dep, ModFile};
use crate::module::{self, ImportPath, Version, is_stdlib_package};
use crate::mvs::{DefaultStatus, Graph, Requirements, ancestors};
use crate::registry::latest_version;
use crate::semver;
use cuecue_syntax::{FileId, parse_file};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Resolves all imports of the module rooted at `module_root`, adding missing dependencies at
/// their latest version and dropping unused ones. Returns the tidied module file.
pub fn tidy(cache: &ModuleCache, module_root: &Path) -> Result<ModFile> {
    let (base, ld, roots) = start(cache, module_root)?;
    let rs = Requirements::new(
        ld.main.clone(),
        base.dep_versions(),
        base.default_major_versions(),
    );
    let rs = ld.tidy_once(&roots, rs, false)?;
    Ok(modfile_from_requirements(&base, &rs))
}

/// Fails with [`Error::NotTidy`] if `tidy` would change the module's dependencies.
pub fn check_tidy(cache: &ModuleCache, module_root: &Path) -> Result<()> {
    let (base, ld, roots) = start(cache, module_root)?;
    let orig = Requirements::new(
        ld.main.clone(),
        base.dep_versions(),
        base.default_major_versions(),
    );
    let rs = ld.tidy_once(&roots, orig.clone(), true)?;
    if rs.roots() != orig.roots() || rs.default_major_versions() != orig.default_major_versions() {
        return Err(Error::NotTidy { reason: None });
    }
    Ok(())
}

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
    Ok(modfile_from_requirements(&mf, &rs))
}

/// `resolveModuleVersion`: a query like `foo.com/bar@v1.2` to a concrete version.
fn resolve_module_version(
    cache: &ModuleCache,
    rs: Option<&Requirements>,
    v: &str,
) -> Result<Version> {
    let none = |m: String| Error::Resolve(format!("no versions found {m}"));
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
        return Err(none(format!("(invalid module path in {v:?})")));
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
    let chosen = latest_version(&possible).ok_or_else(|| none(format!("for module {v}")))?;
    Version::new(mpath, chosen)
}

fn read_module_file(root: &Path) -> Result<ModFile> {
    let path = root.join("cue.mod/module.cue");
    let data =
        fs::read(&path).map_err(|e| Error::Resolve(format!("cannot read cue.mod file: {e}")))?;
    ModFile::parse_non_strict(&data, "cue.mod/module.cue")
}

fn start<'a>(cache: &'a ModuleCache, root: &Path) -> Result<(ModFile, Loader<'a>, Vec<String>)> {
    let base = read_module_file(root)?;
    if base.deps.values().any(|d| !d.replace_with.is_empty())
        || root.join("cue.mod/local-module.cue").exists()
    {
        return Err(Error::Resolve(
            "replaceWith and cue.mod/local-module.cue are not supported yet".into(),
        ));
    }
    let main = Version::new(&base.qualified_module(), "")
        .map_err(|e| Error::Resolve(format!("cue.mod/module.cue: invalid module path: {e}")))?;
    let mut imports = BTreeSet::new();
    all_module_imports(root, root, true, &mut imports)?;
    Ok((
        base,
        Loader {
            cache,
            main,
            main_dir: root.to_owned(),
        },
        imports.into_iter().collect(),
    ))
}

fn modfile_from_requirements(old: &ModFile, rs: &Requirements) -> ModFile {
    let defaults = rs.default_major_versions();
    let deps = rs
        .roots()
        .iter()
        .map(|v| {
            let dep = Dep {
                version: v.version().to_owned(),
                default: defaults
                    .get(v.base_path())
                    .is_some_and(|d| d == semver::major(v.version())),
                replace_with: String::new(),
            };
            (v.path().to_owned(), dep)
        })
        .collect();
    ModFile {
        deps,
        ..old.clone()
    }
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
}

/// One load pass over fixed requirements.
struct Pass<'a, 'b> {
    ld: &'b Loader<'a>,
    rs: &'b Requirements,
    graph: OnceCell<std::result::Result<Graph, String>>,
}

impl Loader<'_> {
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
        let tidy = Requirements::new(
            self.main.clone(),
            roots,
            rs.default_major_versions().clone(),
        );
        tidy.graph(self.cache)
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
            let g = rs2.graph(self.cache)?;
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
            .get_or_init(|| self.rs.graph(self.ld.cache).map_err(|e| e.to_string()))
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
        let mut out = Vec::new();
        for imp in imports {
            let mut ip = ImportPath::parse(&imp);
            if let ModRef::Dep(dep) = &m
                && ip.version.is_empty()
                && !is_stdlib_package(&imp)
            {
                let dd = |prefix: &str| self.dependency_default(dep, prefix);
                if let Ok((ModRef::Dep(found), _)) = self.import_from_modules(&imp, &dd) {
                    semver::major(found.version()).clone_into(&mut ip.version);
                    out.push(ip.canonical().to_string());
                    continue;
                }
            }
            out.push(imp);
        }
        Ok((
            Pkg {
                path: path.to_owned(),
                module: Some(m),
                err: None,
            },
            out,
        ))
    }

    /// `DependencyDefaultMajorVersion`: the default major version as seen from a dependency.
    fn dependency_default(&self, dep: &Version, prefix: &str) -> String {
        let Ok(mf) = self.ld.cache.mod_file(dep) else {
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
                let (m, root) = if mpath == self.ld.main.path() {
                    (ModRef::Main, self.ld.main_dir.clone())
                } else {
                    let Ok(mv) = Version::new(&mpath, &v) else {
                        continue;
                    };
                    let root = self.ld.cache.fetch(&mv).map_err(|e| {
                        PkgErr::Other(crate::mvs::wrap_module_error("cannot fetch", &mv, &e))
                    })?;
                    (ModRef::Dep(mv), root)
                };
                let dir = if prefix == ip.path {
                    root.clone()
                } else {
                    root.join(&ip.path[prefix.len() + 1..])
                };
                if m == ModRef::Main && nested_module_between(&root, &dir) {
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
                0 => use_graph = true,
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

// ---- reading files ----

struct CueFile {
    name: String,
    package: String,
    imports: Vec<String>,
    ignore: bool,
    /// The body of an `@if(...)` file attribute.
    build_if: Option<String>,
}

fn is_hidden(name: &str) -> bool {
    name.is_empty() || name.starts_with('.') || name.starts_with('_')
}

fn read_cue_file(path: &Path) -> std::io::Result<CueFile> {
    let src = fs::read_to_string(path)?;
    let res = parse_file(&src, FileId(0));
    let ast = &res.ast;
    let imports = ast[ast.file.imports]
        .iter()
        .filter_map(|i| {
            cuecue_syntax::literal::unquote(i.path.text(&src))
                .ok()?
                .into_string()
                .ok()
        })
        .map(|p| ImportPath::parse(&p).canonical().to_string())
        .collect();
    let mut ignore = false;
    let mut build_if = None;
    for a in &ast[ast.file.attrs] {
        match a.name(&src) {
            "ignore" => ignore = true,
            "if" if build_if.is_none() => build_if = Some(a.body(&src).to_owned()),
            _ => {}
        }
    }
    Ok(CueFile {
        name: path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned()),
        package: ast
            .file
            .package
            .map_or_default(|p| ast.name(p.name).to_owned()),
        imports,
        ignore,
        build_if,
    })
}

/// `shouldIncludePkgFile`: `@ignore()` files never count; dependency modules also drop
/// `_tool.cue`/`_test.cue` files and `@if` files whose condition is false with no tags set.
fn should_include(f: &CueFile, external: bool) -> bool {
    if f.ignore {
        return false;
    }
    if !external {
        return true;
    }
    if f.name.ends_with("_tool.cue") || f.name.ends_with("_test.cue") {
        return false;
    }
    f.build_if
        .as_deref()
        .is_none_or(|e| eval_build_expr(e) == Some(true))
}

/// Evaluates an `@if` expression with every tag unset: identifiers are false; `!`, `&&`, `||`
/// and parentheses combine them. Anything else is `None` (exclude).
fn eval_build_expr(s: &str) -> Option<bool> {
    fn or(t: &mut &str) -> Option<bool> {
        let mut v = and(t)?;
        while let Some(r) = t.trim_start().strip_prefix("||") {
            *t = r;
            v |= and(t)?;
        }
        Some(v)
    }
    fn and(t: &mut &str) -> Option<bool> {
        let mut v = unary(t)?;
        while let Some(r) = t.trim_start().strip_prefix("&&") {
            *t = r;
            v &= unary(t)?;
        }
        Some(v)
    }
    fn unary(t: &mut &str) -> Option<bool> {
        let s = t.trim_start();
        if let Some(r) = s.strip_prefix('!') {
            *t = r;
            return Some(!unary(t)?);
        }
        if let Some(r) = s.strip_prefix('(') {
            *t = r;
            let v = or(t)?;
            *t = t.trim_start().strip_prefix(')')?;
            return Some(v);
        }
        let n = s
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$' || c == '#'))
            .unwrap_or(s.len());
        if n == 0 {
            return None;
        }
        *t = &s[n..];
        Some(false)
    }
    let mut t = s;
    let v = or(&mut t)?;
    t.trim().is_empty().then_some(v)
}

/// `modimports.PackageFiles`: files of package `qualifier` in `dir` and, while matching files
/// are found, its parent directories up to the module root.
fn package_files(dir: &Path, qualifier: &str) -> Vec<CueFile> {
    let mut out = Vec::new();
    let in_cue_mod = dir.components().any(|c| c.as_os_str() == "cue.mod");
    let mut select: BTreeSet<String> = BTreeSet::from([qualifier.to_owned()]);
    let mut dir = dir.to_owned();
    loop {
        let Ok(entries) = fs::read_dir(&dir) else {
            return out;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        let mut in_mod_root = false;
        let mut matched = BTreeSet::new();
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "cue.mod" {
                in_mod_root = true;
            }
            if e.file_type().is_ok_and(|t| t.is_dir())
                || is_hidden(&name)
                || !name.ends_with(".cue")
            {
                continue;
            }
            if let Ok(f) = read_cue_file(&e.path())
                && select.contains(&f.package)
            {
                matched.insert(f.package.clone());
                out.push(f);
            }
        }
        if in_mod_root || in_cue_mod || matched.is_empty() {
            return out;
        }
        select = matched;
        match dir.parent() {
            Some(p) if p != dir => dir = p.to_owned(),
            _ => return out,
        }
    }
}

/// `modimports.AllModuleFiles` + `AllImports`: imports of every non-ignored `.cue` file in the
/// module, skipping hidden directories, `cue.mod` and nested modules.
fn all_module_imports(
    root: &Path,
    dir: &Path,
    top: bool,
    out: &mut BTreeSet<String>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| Error::io(dir, e))?
        .flatten()
        .collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    if !top && entries.iter().any(|e| e.file_name() == "cue.mod") {
        return Ok(());
    }
    let mut dirs = Vec::new();
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if is_dir {
            if name != "cue.mod" && !is_hidden(&name) {
                dirs.push(e.path());
            }
            continue;
        }
        if name == "cue.mod" || is_hidden(&name) || !name.ends_with(".cue") {
            continue;
        }
        let path = e.path();
        let f = read_cue_file(&path).map_err(|err| {
            let shown = path.strip_prefix(root).unwrap_or(&path);
            Error::Resolve(format!("open {}: {}", shown.display(), go_io_error(&err)))
        })?;
        if !f.ignore {
            out.extend(f.imports);
        }
    }
    for d in dirs {
        all_module_imports(root, &d, false, out)?;
    }
    Ok(())
}

/// An I/O error as Go's `syscall.Errno` reads: the OS message in lower case, without Rust's
/// ` (os error N)` suffix.
fn go_io_error(e: &std::io::Error) -> String {
    let s = e.to_string();
    let s = s.split(" (os error ").next().unwrap_or(&s);
    let mut c = s.chars();
    c.next()
        .map_or_default(|f| f.to_lowercase().chain(c).collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn build_exprs() {
        assert_eq!(eval_build_expr("foo"), Some(false));
        assert_eq!(eval_build_expr("!foo"), Some(true));
        assert_eq!(eval_build_expr("!(a || b) && !c"), Some(true));
        assert_eq!(eval_build_expr("a ||"), None);
        assert_eq!(eval_build_expr("a == 1"), None);
    }
}
