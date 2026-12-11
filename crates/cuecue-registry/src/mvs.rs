//! Minimal version selection over a module's requirements (Go's `internal/mod/mvs` and
//! `internal/mod/modrequirements`).
//!
//! As in Go `cue`, the graph is pruned: it holds the main module's direct requirements (the
//! roots, which `tidy` keeps transitively complete) and the requirements of each root, read from
//! their module files.

use crate::cache::ModuleCache;
use crate::error::{Error, Result};
use crate::modfile::ModFile;
use crate::module::{ImportPath, Version};
use crate::semver;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// Source of module files for graph loading; implemented by [`ModuleCache`].
pub(crate) trait ModFiles: Sync {
    fn mod_file(&self, mv: &Version) -> Result<Arc<ModFile>>;
}

impl ModFiles for ModuleCache {
    fn mod_file(&self, mv: &Version) -> Result<Arc<ModFile>> {
        ModuleCache::mod_file(self, mv)
    }
}

/// How a module path's default major version was determined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DefaultStatus {
    Explicit,
    NonExplicit,
    None,
    Ambiguous,
}

#[derive(Clone, Debug)]
struct MajorDefault {
    version: String,
    explicit: bool,
    ambiguous: bool,
}

/// The main module's root requirements plus default major versions.
#[derive(Clone, Debug)]
pub(crate) struct Requirements {
    pub main: Version,
    roots: Vec<Version>,
    max_root: HashMap<String, String>,
    orig_defaults: BTreeMap<String, String>,
    defaults: HashMap<String, MajorDefault>,
}

/// `cmpVersion`: the empty version (the main module) sorts above everything.
fn cmp_version(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => semver::compare(a, b),
    }
}

impl Requirements {
    /// `roots` must be sorted and not contain the main module.
    pub(crate) fn new(
        main: Version,
        mut roots: Vec<Version>,
        defaults: BTreeMap<String, String>,
    ) -> Self {
        roots.retain(|r| r.path() != main.path());
        roots.sort_by(Version::compare);
        let mut max_root: HashMap<String, String> = HashMap::new();
        for r in &roots {
            let e = max_root
                .entry(r.path().to_owned())
                .or_insert_with(|| r.version().to_owned());
            if semver::compare(e, r.version()).is_lt() {
                r.version().clone_into(e);
            }
        }
        let mut rs = Requirements {
            main,
            roots,
            max_root,
            orig_defaults: BTreeMap::new(),
            defaults: HashMap::new(),
        };
        rs.set_defaults(defaults);
        rs
    }

    pub(crate) fn with_defaults(&self, defaults: BTreeMap<String, String>) -> Self {
        let mut rs = self.clone();
        rs.set_defaults(defaults);
        rs
    }

    fn set_defaults(&mut self, defaults: BTreeMap<String, String>) {
        self.defaults = defaults
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    MajorDefault {
                        version: v.clone(),
                        explicit: true,
                        ambiguous: false,
                    },
                )
            })
            .collect();
        self.orig_defaults = defaults;
        for r in &self.roots {
            let major = semver::major(r.version()).to_owned();
            match self.defaults.get_mut(r.base_path()) {
                None => {
                    self.defaults.insert(
                        r.base_path().to_owned(),
                        MajorDefault {
                            version: major,
                            explicit: false,
                            ambiguous: false,
                        },
                    );
                }
                Some(d) if !d.explicit => d.ambiguous = true,
                Some(_) => {}
            }
        }
    }

    pub(crate) fn roots(&self) -> &[Version] {
        &self.roots
    }

    /// The explicit default major versions this was created with.
    pub(crate) fn default_major_versions(&self) -> &BTreeMap<String, String> {
        &self.orig_defaults
    }

    /// The highest root version of `mpath` (with major); the main module is `Some("")`.
    pub(crate) fn root_selected(&self, mpath: &str) -> Option<&str> {
        if mpath == self.main.path() {
            return Some("");
        }
        self.max_root.get(mpath).map(String::as_str)
    }

    pub(crate) fn default_major_version(&self, base: &str) -> (&str, DefaultStatus) {
        match self.defaults.get(base) {
            None => ("", DefaultStatus::None),
            Some(d) if d.ambiguous => ("", DefaultStatus::Ambiguous),
            Some(d) if d.explicit => (&d.version, DefaultStatus::Explicit),
            Some(d) => (&d.version, DefaultStatus::NonExplicit),
        }
    }

    /// Loads the requirements of every root and runs MVS. Module files load in parallel.
    pub(crate) fn graph(&self, src: &dyn ModFiles) -> Result<Graph> {
        let mut g = Graph::new(self.main.clone());
        g.require(&self.main, self.roots.clone());
        let mut todo: Vec<&Version> = self
            .roots
            .iter()
            .filter(|r| r.version() != "none" && !r.version().is_empty())
            .collect();
        todo.dedup();
        let results: Vec<Result<Arc<ModFile>>> = std::thread::scope(|s| {
            let handles: Vec<_> = todo
                .iter()
                .map(|m| s.spawn(move || src.mod_file(m)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(Error::Resolve("module file loader panicked".into()))
                    })
                })
                .collect()
        });
        for (m, r) in todo.iter().zip(results) {
            match r {
                Ok(mf) => g.require(m, mf.dep_versions()),
                Err(e) => {
                    return Err(Error::Resolve(format!(
                        "{} requires {m}: {e}",
                        self.main.path()
                    )));
                }
            }
        }
        Ok(g)
    }
}

/// A module requirement graph with the MVS-selected version per module path.
#[derive(Clone, Debug)]
pub(crate) struct Graph {
    main: Version,
    required: HashMap<Version, Vec<Version>>,
    selected: HashMap<String, String>,
}

impl Graph {
    fn new(main: Version) -> Self {
        let mut selected = HashMap::new();
        selected.insert(main.path().to_owned(), main.version().to_owned());
        Graph {
            main,
            required: HashMap::new(),
            selected,
        }
    }

    fn require(&mut self, m: &Version, reqs: Vec<Version>) {
        for dep in &reqs {
            let cur = self.selected(dep.path());
            if cur == "none" || cmp_version(cur, dep.version()).is_lt() {
                self.selected
                    .insert(dep.path().to_owned(), dep.version().to_owned());
            }
        }
        self.required.insert(m.clone(), reqs);
    }

    /// The selected version of a module path, or `"none"`.
    pub(crate) fn selected(&self, path: &str) -> &str {
        self.selected.get(path).map_or("none", String::as_str)
    }

    /// The main module first, then every other selected module sorted by path.
    pub(crate) fn build_list(&self) -> Vec<Version> {
        let mut rest: Vec<Version> = self
            .selected
            .iter()
            .filter(|(p, _)| *p != self.main.path())
            .map(|(p, v)| Version::unchecked(p.clone(), v.clone()))
            .collect();
        rest.sort_by(Version::compare);
        let mut list = vec![self.main.clone()];
        list.extend(rest);
        list
    }
}

/// The modules selected for a main module: its build list after minimal version selection.
#[derive(Clone, Debug)]
pub struct ResolvedModules {
    /// The main module (version empty).
    pub main: Version,
    /// Selected dependency versions, sorted by path; excludes the main module.
    pub modules: Vec<Version>,
    /// Explicit default major versions (from `default: true` and the main module).
    pub default_major_versions: BTreeMap<String, String>,
    pub(crate) rs: Requirements,
}

impl ResolvedModules {
    /// The selected version of a module path with major version (`foo.com/bar@v1`).
    pub fn selected(&self, mpath: &str) -> Option<&Version> {
        self.modules.iter().find(|m| m.path() == mpath)
    }

    /// Finds the module providing a package, the way `cue` resolves imports: every module
    /// whose path is a prefix of the import path (major version from the import, else the
    /// default) is fetched and checked for a directory with `.cue` files. Returns the module
    /// and the package directory; `Ok(None)` if no module provides it (or it is in the main
    /// module, which the loader handles). More than one candidate is an ambiguity error.
    pub fn locate_package(
        &self,
        cache: &ModuleCache,
        import_path: &str,
    ) -> Result<Option<(Version, PathBuf)>> {
        let ip = ImportPath::parse(import_path);
        let mut found = Vec::new();
        for prefix in ancestors(&ip.path) {
            let major = if ip.version.is_empty() {
                match self.rs.default_major_version(prefix) {
                    (v, DefaultStatus::Explicit | DefaultStatus::NonExplicit) => v.to_owned(),
                    _ => self
                        .default_major_versions
                        .get(prefix)
                        .cloned()
                        .unwrap_or_default(),
                }
            } else {
                ip.version.clone()
            };
            if major.is_empty() {
                continue;
            }
            let Some(m) = self.selected(&format!("{prefix}@{major}")) else {
                continue;
            };
            let root = cache.fetch(m)?;
            let dir = if prefix == ip.path {
                root
            } else {
                root.join(&ip.path[prefix.len() + 1..])
            };
            if crate::tidy::has_cue_files(&dir) {
                found.push((m.clone(), dir));
            }
        }
        match found.len() {
            0 | 1 => Ok(found.pop()),
            _ => Err(Error::Resolve(format!(
                "ambiguous import: found package {import_path} in multiple modules: {}",
                found
                    .iter()
                    .map(|(m, _)| m.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }
}

/// `p`, then each parent directory, up to the first element.
pub(crate) fn ancestors(p: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(p), |p| p.rfind('/').map(|i| &p[..i]))
}

impl ModuleCache {
    /// Runs minimal version selection for a main module file: loads the module files of its
    /// dependencies (from the cache, else the registry) and selects one version per module.
    pub fn resolve(&self, main: &ModFile) -> Result<ResolvedModules> {
        let main_v = Version::new(&main.qualified_module(), "")?;
        let defaults = main.default_major_versions();
        let rs = Requirements::new(main_v.clone(), main.dep_versions(), defaults.clone());
        let g = rs.graph(self)?;
        let modules = g.build_list().into_iter().skip(1).collect();
        Ok(ResolvedModules {
            main: main_v,
            modules,
            default_major_versions: defaults,
            rs,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fmt::Write as _;

    struct Fake(HashMap<String, Arc<ModFile>>);
    impl ModFiles for Fake {
        fn mod_file(&self, mv: &Version) -> Result<Arc<ModFile>> {
            self.0
                .get(&mv.to_string())
                .cloned()
                .ok_or_else(|| Error::NotFound {
                    module: mv.to_string(),
                    host: None,
                })
        }
    }

    fn mf(module: &str, deps: &[(&str, &str)]) -> Arc<ModFile> {
        let mut src = format!("module: \"{module}\"\nlanguage: version: \"v0.9.0\"\n");
        for (p, v) in deps {
            let _ = writeln!(src, "deps: \"{p}\": v: \"{v}\"");
        }
        Arc::new(ModFile::parse(src.as_bytes(), "x").unwrap())
    }

    #[test]
    fn selects_maximum_of_minimums() {
        let fake = Fake(HashMap::from([
            (
                "a.com@v0.1.0".to_owned(),
                mf("a.com@v0", &[("c.com@v0", "v0.2.0")]),
            ),
            ("c.com@v0.1.0".to_owned(), mf("c.com@v0", &[])),
            (
                "b.com@v1.0.0".to_owned(),
                mf(
                    "b.com@v1",
                    &[("c.com@v0", "v0.3.0"), ("d.com@v0", "v0.1.0")],
                ),
            ),
        ]));
        let main = Version::new("main.com@v0", "").unwrap();
        let roots = ["a.com@v0.1.0", "b.com@v1.0.0", "c.com@v0.1.0"]
            .map(|s| Version::parse(s).unwrap())
            .to_vec();
        let rs = Requirements::new(main, roots, BTreeMap::new());
        let g = rs.graph(&fake).unwrap();
        let list: Vec<String> = g.build_list().iter().map(ToString::to_string).collect();
        assert_eq!(
            list,
            [
                "main.com@v0",
                "a.com@v0.1.0",
                "b.com@v1.0.0",
                "c.com@v0.3.0",
                "d.com@v0.1.0"
            ]
        );
        assert_eq!(rs.root_selected("c.com@v0"), Some("v0.1.0"));
        assert_eq!(
            rs.default_major_version("b.com"),
            ("v1", DefaultStatus::NonExplicit)
        );
        assert_eq!(g.selected("zzz@v0"), "none");
        let missing = Requirements::new(
            Version::new("main.com@v0", "").unwrap(),
            vec![Version::parse("x.com@v0.1.0").unwrap()],
            BTreeMap::new(),
        );
        assert!(
            missing
                .graph(&fake)
                .unwrap_err()
                .to_string()
                .contains("x.com@v0.1.0")
        );
    }

    #[test]
    fn ambiguous_defaults() {
        let roots = ["a.com@v0.1.0", "a.com@v1.0.0"]
            .map(|s| Version::parse(s).unwrap())
            .to_vec();
        let main = Version::new("main.com@v0", "").unwrap();
        let rs = Requirements::new(main.clone(), roots.clone(), BTreeMap::new());
        assert_eq!(
            rs.default_major_version("a.com").1,
            DefaultStatus::Ambiguous
        );
        let rs = Requirements::new(
            main,
            roots,
            BTreeMap::from([("a.com".to_owned(), "v1".to_owned())]),
        );
        assert_eq!(
            rs.default_major_version("a.com"),
            ("v1", DefaultStatus::Explicit)
        );
    }
}
