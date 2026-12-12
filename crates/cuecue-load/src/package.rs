//! Building one package from directories: file selection, package clauses, build
//! attributes and ancestor directories (Go's `importPkg` and `fileProcessor`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use crate::attr::{Exclude, should_build};
use crate::error::LoadError;
use crate::filetype::FileKind;
use crate::fs::FileSystem;
use crate::instance::File;
use crate::loader::Loader;
use crate::modfile::Module;
use crate::path::{base, join, parent};

/// Where files are read from: the main filesystem or a dependency module's.
pub(crate) struct Loc<'f> {
    pub(crate) fs: &'f dyn FileSystem,
    /// `None` for the main filesystem; else how paths in `fs` are shown.
    pub(crate) display_root: Option<&'f str>,
    pub(crate) module: Option<Arc<Module>>,
    pub(crate) version: Option<String>,
    /// The dependency module (`path@version`, as the resolver names it) whose files these are;
    /// `None` for the main module.
    pub(crate) dep: Option<&'f str>,
}

impl Loc<'_> {
    pub(crate) fn external(&self) -> bool {
        self.display_root.is_some()
    }
}

/// Which package of a directory to load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The named package (`_`: files without a package clause).
    Named(String),
    /// The first package found; a second one is an error.
    First,
    /// Every package (Go's `Package: "*"`).
    All,
}

/// A package being collected.
#[derive(Debug, Default)]
pub(crate) struct Built {
    /// The package name; empty until the first file decides it.
    pub(crate) name: String,
    pub(crate) files: Vec<Arc<File>>,
    /// Excluded files: (display path, reason, counts as an excluded file of this package).
    pub(crate) ignored: Vec<(String, String, bool)>,
    pub(crate) other_files: Vec<String>,
    first_file: String,
}

impl Built {
    fn has_any(&self) -> bool {
        !self.files.is_empty() || !self.ignored.is_empty()
    }

    /// Go's `NoFilesError`, if no file was selected.
    pub(crate) fn no_files(&self, display: &str) -> Option<LoadError> {
        if !self.files.is_empty() {
            return None;
        }
        let dummy = self
            .ignored
            .iter()
            .filter(|(p, _, _)| base(p).starts_with('_'))
            .count();
        if self.ignored.len() > dummy {
            let mut s = format!("build constraints exclude all CUE files in {display}:");
            for (p, why, _) in &self.ignored {
                let _ = write!(s, "\n    {p}: {why}");
            }
            return Some(LoadError::new(s));
        }
        Some(LoadError::new(format!("no CUE files in {display}")))
    }

    /// Files of this package excluded by build attributes or the test/tool rules.
    pub(crate) fn excluded(&self) -> usize {
        self.ignored.iter().filter(|i| i.2).count()
    }
}

/// A request to [`Loader::import_pkg`].
pub(crate) struct Request<'r, 'f> {
    pub(crate) loc: &'r Loc<'f>,
    /// (stop, dir) pairs: each `dir` is scanned, then its ancestors up to `stop`.
    pub(crate) dirs: Vec<(String, String)>,
    pub(crate) mode: Mode,
    /// Whether ancestor directories may contribute files (inside a module).
    pub(crate) ancestors: bool,
    /// Error message prefix for a second package in the directory, relative to the module.
    pub(crate) rel_dir: String,
}

struct Processor<'r, 'f, 'l, 'a> {
    l: &'l Loader<'a>,
    req: &'r Request<'r, 'f>,
    pkgs: BTreeMap<String, Built>,
    /// The package files go to unless `Mode::All` picks another.
    main: Built,
    ignore_other: bool,
}

impl Processor<'_, '_, '_, '_> {
    /// Go's `fileProcessor.add`. Returns whether the file counts as added.
    fn add(&mut self, dir: &str, name: &str, same_dir: bool) -> Result<bool, LoadError> {
        let loc = self.req.loc;
        let path = join(dir, name);
        let display = self.l.display(loc, &path);
        for prefix in ['.', '_'] {
            if name.starts_with(prefix) {
                if same_dir {
                    self.main.ignored.push((
                        display,
                        format!("filename starts with a '{prefix}'"),
                        false,
                    ));
                }
                return Ok(false);
            }
        }
        let file = self.l.parse_file(loc, &path)?;
        self.l.check_version_attr(loc, &path, &file)?;
        let pkg = file.package.clone().unwrap_or_else(|| "_".into());
        let all = self.req.mode == Mode::All;
        let target_is_main = if pkg == self.main.name && (same_dir || pkg != "_") {
            true
        } else if all && pkg != "_" {
            if !self.pkgs.contains_key(&pkg) {
                if !same_dir {
                    return Ok(false);
                }
                self.pkgs.insert(
                    pkg.clone(),
                    Built {
                        name: pkg.clone(),
                        ..Built::default()
                    },
                );
            }
            false
        } else if pkg != "_" {
            true
        } else {
            if same_dir {
                if let Some(d) = file.parsed.diagnostics.first() {
                    return Err(self.l.syntax_error(loc, &file, d));
                }
                self.main
                    .ignored
                    .push((display, "no package name".into(), false));
            }
            return Ok(false);
        };
        let ignore_other = self.ignore_other;
        let target = if target_is_main {
            &mut self.main
        } else {
            self.pkgs.get_mut(&pkg).unwrap_or(&mut self.main)
        };
        let external = loc.external();
        let mut tag_is_set = |t: &str| !external && self.l.tag_is_set(t);
        match should_build(&file.parsed.ast, &file.src, &mut tag_is_set) {
            Ok(()) => {}
            Err(Exclude::Excluded(why, _)) => {
                target.ignored.push((display, why, pkg == target.name));
                return Ok(true);
            }
            Err(Exclude::Invalid(why, off)) => {
                return Err(LoadError::at(
                    why,
                    off.and_then(|o| self.l.pos(loc, &file, o)),
                ));
            }
        }
        if pkg != "_" {
            if target.name.is_empty() {
                target.name.clone_from(&pkg);
                name.clone_into(&mut target.first_file);
            } else if pkg != target.name {
                if ignore_other {
                    let why = format!("package is {pkg}, want {}", target.name);
                    target.ignored.push((display, why, false));
                    return Ok(false);
                }
                if !all {
                    return Err(multiple_packages(
                        &self.req.rel_dir,
                        [&target.name, &pkg],
                        [&target.first_file, name],
                    ));
                }
            }
        }
        if name.ends_with("_test.cue") && !self.l.cfg.tests {
            let why = "_test.cue files excluded in non-test mode".to_owned();
            target.ignored.push((display, why, true));
        } else if name.ends_with("_tool.cue") && !self.l.cfg.tools {
            let why = "_tool.cue files excluded in non-cmd mode".to_owned();
            target.ignored.push((display, why, true));
        } else {
            target.files.push(file);
        }
        Ok(true)
    }
}

/// Go's `MultiplePackageError`.
pub(crate) fn multiple_packages(dir: &str, pkgs: [&str; 2], files: [&str; 2]) -> LoadError {
    LoadError::new(format!(
        "found packages {:?} ({}) and {:?} ({}) in {:?}",
        pkgs[0], files[0], pkgs[1], files[1], dir
    ))
}

/// Sorts files like Go's `normalizeFiles`: shallower paths first, then by name.
pub(crate) fn sort_files(files: &mut [Arc<File>]) {
    files.sort_by(|a, b| {
        let depth = |p: &str| p.bytes().filter(|&c| c == b'/').count();
        depth(&a.path)
            .cmp(&depth(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });
}

impl Loader<'_> {
    /// The file names (not directories) in `dir`, or `None` if it does not exist.
    #[allow(clippy::unused_self)]
    pub(crate) fn file_names(
        &self,
        fs: &dyn FileSystem,
        dir: &str,
    ) -> Result<Option<Vec<String>>, LoadError> {
        match fs.read_dir(dir) {
            Ok(es) => Ok(Some(
                es.into_iter()
                    .filter(|e| !e.is_dir)
                    .map(|e| e.name)
                    .collect(),
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(LoadError::new(format!(
                "import failed reading dir {dir}: {e}"
            ))),
        }
    }

    /// Collects the package(s) of a request (Go's `importPkg`). Packages are sorted by name;
    /// those with neither files nor excluded files are dropped.
    pub(crate) fn import_pkg(&self, req: &Request<'_, '_>) -> Result<Vec<Built>, LoadError> {
        let mut p = Processor {
            l: self,
            req,
            pkgs: BTreeMap::new(),
            main: Built::default(),
            ignore_other: false,
        };
        match &req.mode {
            Mode::Named(n) => {
                p.main.name.clone_from(n);
                p.ignore_other = true;
            }
            Mode::All => {
                p.main.name = "_".into();
                p.ignore_other = true;
            }
            Mode::First => {}
        }
        let primary = req.dirs.first().map_or_default(|d| d.1.clone());
        for (stop, start) in &req.dirs {
            let mut dir = start.clone();
            let mut first = true;
            while let Some(names) = self.file_names(req.loc.fs, &dir)? {
                let mut added = false;
                for n in &names {
                    if FileKind::of_path(n) == Some(FileKind::Cue) {
                        added |= p.add(&dir, n, dir == primary)?;
                    } else if dir == primary {
                        p.main.other_files.push(n.clone());
                    }
                }
                let is_root = {
                    let m = join(&dir, "cue.mod");
                    req.loc.fs.is_dir(&m) || req.loc.fs.is_file(&m)
                };
                if p.main.name.is_empty()
                    || !req.ancestors
                    || is_root
                    || &dir == stop
                    || (first && !added)
                {
                    break;
                }
                p.ignore_other = true;
                let Some(up) = parent(&dir) else { break };
                dir = up.to_owned();
                first = false;
            }
        }
        let mut out = Vec::new();
        if p.main.has_any() || p.pkgs.is_empty() {
            out.push(p.main);
        }
        out.extend(p.pkgs.into_values().filter(Built::has_any));
        out.sort_by(|a, b| a.name.cmp(&b.name));
        for b in &mut out {
            sort_files(&mut b.files);
            b.ignored.sort_by(|x, y| {
                let depth = |p: &str| p.bytes().filter(|&c| c == b'/').count();
                depth(&x.0).cmp(&depth(&y.0)).then_with(|| x.0.cmp(&y.0))
            });
        }
        Ok(out)
    }
}
