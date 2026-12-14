//! Command-line style arguments: directories, `./...` patterns and files (Go's
//! `importPaths`, `matchPackagesInFS` and `cueFilesPackage`).

use std::collections::{BTreeMap, BTreeSet};

use crate::error::LoadError;
use crate::filetype::{FileKind, extension};
use crate::form::Form;
use crate::fs::FileSystem;
use crate::instance::{Content, DataFile, Instance, Interpretation, SchemaTags};
use crate::loader::{Loader, SkipReason, SkippedDir};
use crate::package::{Built, Loc, Mode, Request, multiple_packages};
use crate::path::{ImportPath, base, is_local, join, rel, resolve, within};
use crate::resolver::AbsolutePackage;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Inputs {
    All,
    CueSource,
}

/// A package pattern that failed to match still participates in tag injection.
/// Argument expansion errors stop loading before tag injection.
pub(crate) enum PackageMatch {
    Found(Vec<Instance>),
    Failed(LoadError),
}

impl PackageMatch {
    fn unmatched(pattern: &str) -> Self {
        Self::Failed(LoadError::new(format!(
            "cue: {pattern:?} matched no packages"
        )))
    }
}

impl Loader<'_> {
    fn local_display(arg_path: &str) -> String {
        let c = resolve("", arg_path.trim_start_matches("./")).unwrap_or_default();
        if arg_path.starts_with("..") {
            let ups = arg_path.split('/').take_while(|s| *s == "..").count();
            let rest: Vec<&str> = arg_path
                .split('/')
                .skip(ups)
                .filter(|s| !s.is_empty() && *s != ".")
                .collect();
            let mut s = "../".repeat(ups);
            s.push_str(&rest.join("/"));
            return s.trim_end_matches('/').to_owned();
        }
        if c.is_empty() {
            ".".into()
        } else {
            format!("./{c}")
        }
    }

    /// The directory relative to the module root (or the working directory), for
    /// `found packages ... in "x"` messages.
    pub(crate) fn rel_dir(&self, dir: &str) -> String {
        let base = self.root.as_deref().unwrap_or(&self.dir);
        let r = rel(dir, base);
        if r.is_empty() {
            ".".into()
        } else {
            r.to_owned()
        }
    }

    /// Go's `Instances` checks of package arguments with a version: a single one with an
    /// absolute version (`foo.com/bar@v1.2.3`) is loaded from its module as the main module
    /// (`loadAbsPackage`); a major version alone needs a main module to resolve it.
    pub(crate) fn absolute_package(
        &self,
        pkgs: &[&str],
    ) -> Result<Option<AbsolutePackage>, LoadError> {
        let version = |p: &str| ImportPath::parse(p).version;
        let is_abs = |p: &&str| {
            let v = version(p);
            !v.is_empty() && !is_major_version(&v)
        };
        let abs = pkgs.iter().any(is_abs);
        if abs && pkgs.len() > 1 {
            return Err(LoadError::new(
                "only a single package with absolute version may be specified",
            ));
        }
        if self.module.as_ref().is_none_or(|m| m.path.is_empty()) {
            for p in pkgs {
                let v = version(p);
                if is_major_version(&v) {
                    return Err(LoadError::new(format!(
                        "package {p}: {v} is not a valid version to use as an argument; use a fully qualified version like {v}.0.0, {v}.latest, or @latest"
                    )));
                }
            }
        }
        if !abs {
            return Ok(None);
        }
        let Some(r) = self.resolver else {
            return Err(LoadError::new(format!(
                "cannot resolve {:?}: no module registry",
                pkgs[0]
            )));
        };
        r.absolute_package(pkgs[0])
            .map(Some)
            .map_err(LoadError::new)
    }

    /// Go's checks of a local package argument `orig` naming `dir`: inside a module it
    /// must lie in the module root (`importPathFromAbsDir`), and without a qualifier it must
    /// not be a file (`appendExpandedUnqualifiedPackagePath`).
    fn check_local(&self, orig: &str, dir: &str, explicit: bool) -> Result<(), LoadError> {
        if self.module.as_ref().is_some_and(|m| !m.path.is_empty())
            && let Some(root) = &self.root
            && !within(dir, root)
        {
            return Err(LoadError::new(format!(
                "cannot determine import path for {orig:?} (dir outside of root)"
            )));
        }
        if !explicit
            && let Some(module) = &self.module
            && !module.path.is_empty()
        {
            let mut ip = ImportPath::parse(&module.path);
            ip.path = join(&ip.path, rel(dir, &module.root));
            if !ip.in_module(&module.path) {
                return Err(LoadError::new(format!(
                    "internal error: local import path {orig:?} in module {:?} has resulted in non-internal package {:?}",
                    module.path,
                    ip.unqualified()
                )));
            }
        }
        if !explicit && !self.fs.is_dir(dir) && self.fs.is_file(dir) {
            return Err(LoadError::new(format!(
                "{orig} is a file and not a package directory"
            )));
        }
        Ok(())
    }

    fn non_local_package(&self, a: &str, ip: &ImportPath) -> Result<PackageMatch, LoadError> {
        if ip.path.contains("...") {
            let module = self.module.as_ref().map_or("", |m| m.path.as_str());
            if module.is_empty() || ip.in_module(module) {
                // Go expands the pattern to check package names and @if
                // tags before matchPackages returns no nonlocal packages.
                let base = cuecue_syntax::module_path::split_path_version(module).0;
                let root = self.root.as_deref().unwrap_or(&self.dir);
                self.walk_pattern(rel(&ip.path, base), root, |dir, _| {
                    self.dir_package(&self.main_loc(), dir, ip, None)
                        .map(|_| ())
                })?;
                return Ok(PackageMatch::unmatched(a));
            }
            return Err(LoadError::new(format!(
                "pattern not allowed in external package path {a:?}"
            )));
        }
        let inst = match self.import(a) {
            Ok(inst) => inst,
            Err(err) => return Ok(PackageMatch::Failed(err)),
        };
        let mut i = (*inst).clone();
        a.clone_into(&mut i.import_path);
        Ok(PackageMatch::Found(vec![i]))
    }

    pub(crate) fn load_pkg_arg(&self, orig: &str) -> Result<PackageMatch, LoadError> {
        let a = &clean_pattern(orig);
        // Go's meta packages (`isMetaPackage`) match nothing: `matchPackages` is unimplemented.
        if matches!(a.as_str(), "std" | "cmd" | "all") {
            return Ok(PackageMatch::unmatched(a));
        }
        // A local :* asks Go to infer the package even with an explicit
        // package option. The selected package gets the normal import path.
        let inferred = a.strip_suffix(":*").filter(|p| is_local(p));
        let ip = ImportPath::parse(inferred.unwrap_or(a));
        if ip.explicit && ip.qualifier == "_" {
            return Err(LoadError::new(format!(
                "invalid import path qualifier _ in {a:?}"
            )));
        }
        let mode = if inferred.is_some() {
            Mode::First
        } else if ip.explicit {
            Mode::Named(ip.qualifier.clone())
        } else {
            match self.cfg.package.as_deref() {
                Some("*") => Mode::All,
                Some(n) if !n.is_empty() => Mode::Named(n.to_owned()),
                _ => Mode::First,
            }
        };
        let path = if ip.path.is_empty() && ip.explicit {
            "."
        } else {
            ip.path.as_str()
        };
        if !is_local(path) {
            return self.non_local_package(a, &ip);
        }
        if path.contains("...") {
            let out = self.match_fs(path, &mode, a)?;
            // Go's `warnUnmatched`.
            if out.is_empty() {
                return Ok(PackageMatch::unmatched(inferred.unwrap_or(a)));
            }
            return Ok(PackageMatch::Found(out));
        }
        let Some(dir) = resolve(&self.dir, path) else {
            return Err(LoadError::new(format!("cannot find package {path:?}")));
        };
        self.check_local(orig, &dir, ip.explicit)?;
        let display = Self::local_display(path);
        let loc = self.main_loc();
        let mode = if mode == Mode::First {
            self.dir_package(&loc, &dir, &ip, inferred)?
        } else {
            mode
        };
        if !self.fs.is_dir(&dir) {
            return Ok(PackageMatch::Failed(LoadError::new(format!(
                "cannot find package {display:?}"
            ))));
        }
        if let (Some(root), true) = (&self.root, self.module.is_some())
            && !within(&dir, &join(root, "cue.mod"))
        {
            // A directory of a nested module (its own `cue.mod/module.cue`) is not ours.
            let mut d = dir.as_str();
            while d != root.as_str() && within(d, root) {
                if self.fs.read_file(&join(d, "cue.mod/module.cue")).is_ok() {
                    return Err(LoadError::new(format!(
                        "cannot determine import path for {path:?} (directory is in a nested module)"
                    )));
                }
                d = d.rsplit_once('/').map_or("", |(p, _)| p);
            }
        }
        // Go drops a package without any file, so the pattern matches nothing.
        if !self
            .fs
            .read_dir(&dir)
            .is_ok_and(|es| es.iter().any(|e| !e.is_dir))
        {
            return Ok(PackageMatch::unmatched(&display));
        }
        let req = Request {
            loc: &loc,
            dirs: vec![(
                self.root.clone().unwrap_or_else(|| self.dir.clone()),
                dir.clone(),
            )],
            mode,
            ancestors: self.root.is_some(),
            rel_dir: self.rel_dir(&dir),
        };
        let mut out = Vec::new();
        for b in self.import_pkg(&req)? {
            if !self.cfg.data_files
                && let Some(e) = b.no_files(&display)
            {
                return Ok(PackageMatch::Failed(e));
            }
            out.push(self.instance(&loc, b, &dir, &display, inferred.unwrap_or(a)));
        }
        Ok(PackageMatch::Found(out))
    }

    /// The package of a directory argument without qualifier: the one named like the
    /// directory, else the only one (Go's `appendExpandedUnqualifiedPackagePath`).
    fn dir_package(
        &self,
        loc: &Loc<'_>,
        dir: &str,
        ip: &ImportPath,
        display: Option<&str>,
    ) -> Result<Mode, LoadError> {
        let Some(names) = self.file_names(loc.fs, dir)? else {
            return Ok(Mode::First);
        };
        let mut pkgs: Vec<(String, String)> = Vec::new();
        for n in names {
            if n.starts_with(['.', '_']) || FileKind::of_path(&n) != Some(FileKind::Cue) {
                continue;
            }
            let f = self.parse_file(loc, &join(dir, &n))?;
            if self.should_build(&f, loc).is_err() {
                continue;
            }
            let Some(p) = &f.package else { continue };
            if !ip.qualifier.is_empty() && *p == ip.qualifier {
                return Ok(Mode::Named(p.clone()));
            }
            pkgs.push((p.clone(), n));
        }
        let Some((first, ff)) = pkgs.first() else {
            return Ok(Mode::First);
        };
        if let Some((p, f)) = pkgs.iter().find(|(p, _)| p != first) {
            let name = display.map_or_else(|| self.rel_dir(dir), str::to_owned);
            return Err(multiple_packages(&name, [first, p], [ff, f]));
        }
        Ok(Mode::Named(first.clone()))
    }

    /// `./...` patterns (Go's `matchPackagesInFS`).
    fn match_fs(&self, pattern: &str, mode: &Mode, arg: &str) -> Result<Vec<Instance>, LoadError> {
        let mod_root = self.root.clone().unwrap_or_else(|| self.dir.clone());
        let loc = self.main_loc();
        let mut out = Vec::new();
        self.walk_pattern(pattern, &self.dir, |dir, r| {
            let display = if r.is_empty() {
                ".".to_owned()
            } else {
                format!("./{r}")
            };
            let m = if *mode == Mode::First {
                self.dir_package(
                    &loc,
                    dir,
                    &ImportPath::default(),
                    arg.ends_with(":*").then_some(display.as_str()),
                )?
            } else {
                mode.clone()
            };
            let req = Request {
                loc: &loc,
                dirs: vec![(mod_root.clone(), dir.to_owned())],
                mode: m,
                ancestors: self.root.is_some(),
                rel_dir: self.rel_dir(dir),
            };
            for b in self.import_pkg(&req)? {
                if b.no_files(&display).is_none()
                    || self.cfg.data_files && (!b.other_files.is_empty() || !b.ignored.is_empty())
                {
                    let ip = if arg.contains(':') && !arg.ends_with(":*") {
                        format!("{display}:{}", b.name)
                    } else {
                        display.clone()
                    };
                    out.push(self.instance(&loc, b, dir, &display, &ip));
                }
            }
            Ok(())
        })?;
        Ok(out)
    }

    fn walk_pattern(
        &self,
        pattern: &str,
        from: &str,
        mut select: impl FnMut(&str, &str) -> Result<(), LoadError>,
    ) -> Result<(), LoadError> {
        let before = &pattern[..pattern.find("...").unwrap_or(pattern.len())];
        let dir_part = before.rfind('/').map_or("", |i| &before[..=i]);
        let Some(root) = resolve(from, dir_part) else {
            return Err(LoadError::new(format!("cannot find package {pattern:?}")));
        };
        let mod_root = self.root.clone().unwrap_or_else(|| self.dir.clone());
        if !within(&root, &mod_root) {
            return Err(LoadError::new(format!(
                "cue: pattern {pattern} refers to dir {root}, outside module root {mod_root}"
            )));
        }
        let clean = crate::embed::clean_path(pattern);
        let segs: Vec<&str> = clean.split("...").collect();
        let suffix = if clean.ends_with("/...") { "/" } else { "" };
        let matches = |rel: &str| match_segments(&format!("{rel}{suffix}"), &segs);
        let excluded: BTreeSet<String> = self
            .cfg
            .exclude
            .iter()
            .filter_map(|e| resolve("", e))
            .filter(|e| !e.is_empty())
            .collect();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let top = dir == root;
            let Ok(entries) = self.fs.read_dir(&dir) else {
                if !top {
                    self.skip(&dir, &mod_root, SkipReason::Unreadable);
                }
                continue;
            };
            let r = rel(&dir, from);
            let relp = if r.is_empty() { "." } else { r };
            if within(&dir, from) && matches(relp) {
                select(&dir, r)?;
            }
            let mut subs = Vec::new();
            for e in entries.iter().filter(|e| e.is_dir && !e.symlink) {
                let sub = join(&dir, &e.name);
                if sub == join(&root, "cue.mod") {
                    continue;
                }
                let n = e.name.as_str();
                let reason = if n.starts_with('.') {
                    Some(SkipReason::Dot)
                } else if n.starts_with('_') {
                    Some(SkipReason::Underscore)
                } else if n == "testdata" {
                    Some(SkipReason::Testdata)
                } else if self.fs.is_dir(&join(&sub, "cue.mod"))
                    || self.fs.is_file(&join(&sub, "cue.mod"))
                {
                    Some(SkipReason::NestedModule)
                } else if excluded.contains(rel(&sub, &mod_root)) {
                    Some(SkipReason::Excluded)
                } else {
                    None
                };
                match reason {
                    Some(r) => self.skip(&sub, &mod_root, r),
                    None => subs.push(sub),
                }
            }
            stack.extend(subs.into_iter().rev());
        }
        Ok(())
    }

    /// Records a skipped directory if it holds CUE files somewhere below.
    fn skip(&self, dir: &str, mod_root: &str, reason: SkipReason) {
        let mut stack = vec![dir.to_owned()];
        let mut has_cue = false;
        while let Some(d) = stack.pop() {
            let Ok(es) = self.fs.read_dir(&d) else {
                has_cue = true;
                break;
            };
            if es.iter().any(|e| !e.is_dir && e.name.ends_with(".cue")) {
                has_cue = true;
                break;
            }
            stack.extend(es.iter().filter(|e| e.is_dir).map(|e| join(&d, &e.name)));
        }
        if has_cue {
            self.skipped.borrow_mut().push(SkippedDir {
                path: rel(dir, mod_root).to_owned(),
                reason,
            });
        }
    }

    fn check_cue_form(
        &self,
        loc: &Loc<'_>,
        file: &crate::File,
        scope: Scope,
    ) -> Result<(), LoadError> {
        // The protobuf JSON interpretation defaults to the data form.
        let Some(form) = scope.form.or(scope.protobuf.then_some(Form::Data)) else {
            return Ok(());
        };
        let check = |issues: Vec<(String, u32)>| {
            let errs = issues
                .into_iter()
                .map(|(m, off)| LoadError::at(m, self.pos(loc, file, off)))
                .collect();
            // Go's getCUESyntax interprets a CUE file before the instance
            // exists. Its decoder cannot use another file as a schema yet.
            LoadError::join(errs).or_else(|| {
                scope
                    .protobuf
                    .then(|| LoadError::new("no schema specified for protobuf interpretation."))
            })
        };
        let ast = &file.parsed.ast;
        // A module resolves imports before loading full file bodies. Go's
        // loadPackagesFromArgs wraps a single error from this first pass.
        if !self.cfg.skip_imports && self.module.as_ref().is_some_and(|m| !m.path.is_empty()) {
            let header = crate::form::validate_header(ast, &file.src, form);
            let multiple = header.len() > 1;
            if let Some(mut error) = check(header) {
                if !multiple {
                    let path = if file.path == "-" {
                        file.path.clone()
                    } else {
                        self.fs.display_path(&file.path)
                    };
                    error.0 = format!("cannot get syntax for {path:?}: {}", error.0);
                }
                return Err(error);
            }
        }
        check(crate::form::validate(ast, &file.src, form)).map_or(Ok(()), Err)
    }

    /// Files named on the command line: one instance of the CUE files, plus the data files
    /// (Go's `cueFilesPackage`).
    #[allow(clippy::too_many_lines)] // mirrors Go's cueFilesPackage
    pub(crate) fn load_files(&self, args: &[&str], inputs: Inputs) -> Result<Instance, LoadError> {
        let loc = self.main_loc();
        let mut b = Built::default();
        let mut data = Vec::new();
        let mut first_file = String::new();
        let mut has_data = false;
        for FileArg {
            name: a,
            kind,
            scope,
        } in parse_file_args(args)?
        {
            let form = scope.form;
            // `-` is the configured stdin, else a file named `-` (e.g. an overlay entry).
            let path = if a == "-" && self.cfg.stdin_data().is_some() {
                Some("-".to_owned())
            } else {
                resolve(&self.dir, a)
            };
            let Some(path) = path else {
                return Err(LoadError::new(format!(
                    "open {a}: no such file or directory"
                )));
            };
            // Go's `modes: input`: `.json`, `.yaml`, `.yml`, `.toml` and `.xml` files default to
            // the `auto` interpretation; `pb` has its own.
            let interpretation = scope.interpretation.or_else(|| {
                let auto = [".json", ".yaml", ".yml", ".toml", ".xml"];
                (scope.kind.is_none() && !scope.protobuf && auto.contains(&extension(a).as_str()))
                    .then_some(Interpretation::Auto)
            });
            // CUE read as a schema (`openapi+cue:`) is data to convert.
            let schema = interpretation.is_some_and(|i| i != Interpretation::Auto);
            if path != "-" {
                self.fs.stat(&path).map_err(|e| {
                    let display = self.fs.display_path(&path);
                    let reason = if e.kind() == std::io::ErrorKind::NotFound {
                        "no such file or directory".to_owned()
                    } else {
                        crate::error::os_err(&e)
                    };
                    LoadError::new(format!("stat {display}: {reason}"))
                })?;
            }
            // Format only original CUE sources. In particular, never write the
            // result of protobuf extraction back to the .proto input.
            if inputs == Inputs::CueSource && (schema || kind != FileKind::Cue) {
                has_data = true;
                continue;
            }
            if let Some(f) = form
                && interpretation.is_none()
                && !scope.protobuf
            {
                f.check_encoding(kind, self.cfg.file_mode.unwrap_or("input"))?;
            }
            if schema || !matches!(kind, FileKind::Cue | FileKind::Unsupported("proto")) {
                let display = self.display(&loc, &path);
                let content =
                    if matches!(kind, FileKind::Binary | FileKind::Unsupported("binarypb")) {
                        self.read_bytes(&self.fs, &path).map(Content::Bytes)
                    } else {
                        self.read_text(&self.fs, &path).map(Content::Text)
                    }
                    .map_err(|e| LoadError::new(format!("open {display}: {e}")))?;
                data.push(DataFile {
                    path,
                    kind,
                    content,
                    // Go decodes text and binary directly to scalar literals.
                    // Neither passes through Decoder.doInterpret.
                    protobuf: scope.protobuf && !matches!(kind, FileKind::Text | FileKind::Binary),
                    interpretation,
                    tags: scope.tags,
                });
                continue;
            }
            let file = if kind == FileKind::Cue {
                self.parse_file(&loc, &path)?
            } else {
                self.parse_proto(&loc, &path)?
            };
            // Go's `fileProcessor.add`: a named file is checked like those of a directory.
            self.check_version_attr(&loc, &path, &file)?;
            if kind == FileKind::Cue {
                self.check_cue_form(&loc, &file, scope)?;
            }
            let display = self.display(&loc, &path);
            match self.should_build(&file, &loc) {
                Ok(()) => {}
                Err(crate::attr::Exclude::Excluded(why, _)) => {
                    b.ignored.push((display, why, true));
                    continue;
                }
                Err(crate::attr::Exclude::Invalid(why, off)) => {
                    return Err(LoadError::at(
                        why,
                        off.and_then(|o| self.pos(&loc, &file, o)),
                    ));
                }
            }
            if let Some(p) = &file.package {
                if b.name.is_empty() {
                    b.name.clone_from(p);
                    base(&path).clone_into(&mut first_file);
                } else if *p != b.name && self.cfg.package.as_deref() != Some("*") {
                    return Err(multiple_packages(
                        ".",
                        [&b.name, p],
                        [&first_file, base(&path)],
                    ));
                }
            }
            let name = base(&path);
            if name.ends_with("_test.cue") && !self.cfg.tests {
                b.ignored.push((
                    display,
                    "_test.cue files excluded in non-test mode".into(),
                    true,
                ));
            } else if name.ends_with("_tool.cue") && !self.cfg.tools {
                b.ignored.push((
                    display,
                    "_tool.cue files excluded in non-cmd mode".into(),
                    true,
                ));
            } else {
                b.files.push(file);
            }
        }
        if !has_data
            && data.is_empty()
            && let Some(e) = b.no_files("command-line-arguments")
        {
            return Err(e);
        }
        // Go's `normalizeFiles`: parent directories first, then by name.
        let key = |p: &str| (p.matches('/').count(), p.to_owned());
        b.files.sort_by_cached_key(|f| key(&f.path));
        data.sort_by_cached_key(|d| key(&d.path));
        let mut inst = self.instance(&loc, b, &self.dir, "command-line-arguments", "");
        inst.data = data;
        Ok(inst)
    }
}

struct FileArg<'a> {
    name: &'a str,
    scope: Scope,
    kind: FileKind,
}

fn cut_scope(a: &str) -> Option<(&str, &str)> {
    let drive = matches!(
        a.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
    );
    (!drive && !a.starts_with(['/', '\\']))
        .then(|| a.split_once(':'))
        .flatten()
}

/// The output file and tags resolved from a single file specification.
#[derive(Debug)]
#[non_exhaustive]
pub struct OutputFile<'a> {
    pub name: &'a str,
    pub kind: FileKind,
    pub form: Option<&'static str>,
    pub interpretation: Option<Interpretation>,
    pub tags: SchemaTags,
    pub compact: bool,
    pub indent_sequences: bool,
}

impl<'a> OutputFile<'a> {
    /// Resolve a qualified file name. The default encoding applies only to stdout.
    pub fn parse(spec: &'a str, default: FileKind) -> Result<Self, LoadError> {
        let (qualifier, name) = match cut_scope(spec) {
            Some(("", _)) => {
                return Err(LoadError::new(format!("empty filetype prefix in {spec:?}")));
            }
            Some((_, "")) => return Err(LoadError::new(format!("empty file name in {spec:?}"))),
            Some((scope, file)) => (Qualifier::parse(scope)?, file),
            None if spec.is_empty() => return Err(LoadError::new("empty file name")),
            None => (Qualifier::default(), spec),
        };
        let file = qualifier.resolve(name, default)?;
        Ok(Self {
            name,
            kind: file.kind,
            form: file.scope.form.map(Form::name),
            interpretation: file.scope.interpretation,
            tags: file.scope.tags,
            compact: qualifier.booleans.get("compact").copied().unwrap_or(false),
            indent_sequences: qualifier
                .booleans
                .get("indentSequences")
                .copied()
                .unwrap_or(true),
        })
    }
}

/// Go's filetypes.ParseArgs validates the complete argument list before
/// the loader checks whether any of the named files exist.
fn parse_file_args<'a>(args: &[&'a str]) -> Result<Vec<FileArg<'a>>, LoadError> {
    let mut files = Vec::new();
    let mut qualifier = Qualifier::default();
    let mut pending = None;
    for (i, &a) in args.iter().enumerate() {
        if let Some((q, file)) = cut_scope(a) {
            if q.is_empty() {
                return Err(LoadError::new(format!("empty filetype prefix in {a:?}")));
            }
            if !file.is_empty() {
                let suggestion = format!("{q}: {file}");
                return Err(LoadError::new(format!(
                    "cannot combine file type and file name; did you mean {suggestion:?}?"
                )));
            }
            if i + 1 == args.len() {
                pending = Some(a);
            }
            if let Some(prefix) = pending {
                return Err(LoadError::new(format!(
                    "scoped qualifier {prefix:?} without file"
                )));
            }
            qualifier = Qualifier::parse(q)?;
            pending = Some(a);
            continue;
        }
        pending = None;
        if a.is_empty() {
            return Err(LoadError::new("empty file name"));
        }
        files.push(qualifier.resolve(a, FileKind::Cue)?);
    }
    Ok(files)
}

/// The encoding can come from the file extension. Check subsidiary tags
/// separately for every file that follows this qualifier.
#[derive(Default)]
struct Qualifier<'a> {
    scope: Scope,
    booleans: BTreeMap<&'a str, bool>,
    strings: BTreeMap<&'a str, &'a str>,
    go: bool,
    conflict: bool,
}

impl<'a> Qualifier<'a> {
    fn parse(q: &'a str) -> Result<Self, LoadError> {
        let mut result = Self::default();
        let sc = &mut result.scope;
        for tag in q.split('+') {
            let (name, value) = tag
                .split_once('=')
                .map_or((tag, None), |(n, v)| (n, Some(v)));
            if matches!(name, "flavor" | "lang") {
                let v = value.ok_or_else(|| {
                    LoadError::new(format!("tag {name:?} must have value ({name}=<value>)"))
                })?;
                if let Some(old) = result.strings.insert(name, v)
                    && old != v
                {
                    return Err(LoadError::new(format!(
                        "conflicting values for tag {name:?}: {old:?} and {v:?}"
                    )));
                }
                continue;
            }
            if matches!(name, "koala" | "compact" | "indentSequences")
                || SchemaTags::default().set(name, true)
            {
                let on = match value {
                    None => true,
                    Some(v) => parse_bool(v).ok_or_else(|| {
                        LoadError::new(format!("invalid boolean value for tag {name:?}"))
                    })?,
                };
                result.booleans.insert(name, on);
                continue;
            }
            // Top-level tags form a set. A duplicate selects the same
            // property again, but two distinct encodings cannot coexist.
            if let Some(i) = Interpretation::from_qualifier(name) {
                result.conflict |= sc.interpretation.replace(i).is_some_and(|old| old != i);
            } else if name == "pb" {
                sc.protobuf = true;
            } else if let Some(f) = Form::from_qualifier(name) {
                result.conflict |= sc.form.replace(f).is_some_and(|old| old != f);
            } else {
                let k = match name {
                    "go" | "code" => {
                        result.go |= name == "go";
                        FileKind::Unsupported("code")
                    }
                    _ => FileKind::from_qualifier(name)
                        .ok_or_else(|| LoadError::new(format!("unknown filetype {name}")))?,
                };
                result.conflict |= sc.kind.replace(k).is_some_and(|old| old != k);
            }
            if value.is_some() {
                return Err(LoadError::new(format!(
                    "cannot specify value for tag {name:?}"
                )));
            }
        }
        Ok(result)
    }

    fn resolve<'f>(&self, name: &'f str, default: FileKind) -> Result<FileArg<'f>, LoadError> {
        let mut scope = self.scope;
        // A scope can be well formed but select incompatible tags. Go
        // checks compatibility when a file actually uses that scope.
        let schema = scope.interpretation.is_some();
        let data = matches!(scope.kind, Some(FileKind::Text | FileKind::Binary));
        if self.conflict
            || schema
                && (scope.protobuf || data || matches!(scope.form, Some(Form::Data | Form::Dag)))
            || data && scope.form.is_some_and(|f| f != Form::Data)
            || scope.kind == Some(FileKind::Unsupported("code")) && (schema || scope.protobuf)
        {
            return Err(LoadError::new("invalid tag combination"));
        }
        let mut kind = match scope.kind {
            Some(k) => k,
            None if scope.interpretation.is_some() => FileKind::Json,
            None if name == "-" && scope.protobuf => {
                // With no filename or explicit encoding, pb selects the
                // binary encoding instead of the JSON interpretation.
                scope.protobuf = false;
                FileKind::Unsupported("binarypb")
            }
            None if name == "-" => default,
            None => FileKind::of_path(name).ok_or_else(|| {
                let ext = extension(name);
                LoadError::new(if ext.is_empty() {
                    format!("no encoding specified for file {name:?}")
                } else {
                    format!("unknown file extension {ext}")
                })
            })?,
        };
        if matches!(kind, FileKind::Text | FileKind::Binary)
            && scope.form.is_some_and(|f| f != Form::Data)
        {
            return Err(LoadError::new(format!(
                "could not determine file type for file {name:?}"
            )));
        }
        let code = matches!(kind, FileKind::Unsupported("go" | "code"));
        for (&tag, &value) in &self.strings {
            match (tag, kind) {
                ("flavor", FileKind::Ini(_)) if value.is_empty() => {}
                ("flavor", FileKind::Ini(_)) => {
                    let Some(&f) = cuecue_encoding::ini::FLAVORS.iter().find(|n| **n == value)
                    else {
                        return Err(LoadError::new(format!(
                            "invalid value {value:?} for tag \"flavor\"; must be one of: {}",
                            cuecue_encoding::ini::FLAVORS.join(", ")
                        )));
                    };
                    kind = FileKind::Ini(Some(f));
                }
                ("lang", _) if code => {
                    if (self.go || kind == FileKind::Unsupported("go")) && value != "go" {
                        return Err(LoadError::new(format!(
                            "conflict on lang; {value:?} provided but need \"go\""
                        )));
                    }
                }
                _ => {
                    return Err(unexpected_tag(
                        tag,
                        code || matches!(kind, FileKind::Ini(_)),
                    ));
                }
            }
        }
        // An implicit default encoding (standard input or a schema
        // interpretation) does not declare any encoding-specific tags.
        let encoding = scope
            .kind
            .or_else(|| (scope.interpretation.is_none() && name != "-").then_some(kind));
        let xml = encoding == Some(FileKind::Unsupported("xml"));
        let compact = matches!(encoding, Some(FileKind::Json | FileKind::Cue));
        let yaml = encoding == Some(FileKind::Yaml);
        let schema = matches!(
            scope.interpretation,
            Some(Interpretation::JsonSchema | Interpretation::OpenApi)
        );
        for (&tag, &value) in &self.booleans {
            let allowed = match tag {
                "koala" if xml => {
                    if value {
                        kind = FileKind::XmlKoala;
                    }
                    true
                }
                "compact" => compact,
                "indentSequences" => yaml,
                "allSchemas" => scope.interpretation == Some(Interpretation::OpenApi),
                "openOnlyWhenExplicit" => scope.interpretation == Some(Interpretation::JsonSchema),
                "strict" | "strictKeywords" | "strictFeatures" => schema,
                _ => false,
            };
            if !allowed {
                return Err(unexpected_tag(tag, xml || compact || yaml || schema));
            }
            scope.tags.set(tag, value);
        }
        Ok(FileArg { name, scope, kind })
    }
}

/// Go distinguishes an unknown field in a defined tag schema from a
/// qualifier that accepts no tags of this type at all.
fn unexpected_tag(name: &str, has_schema: bool) -> LoadError {
    LoadError::new(if has_schema {
        format!("field {name:?} not allowed")
    } else {
        format!("tag {name} is not allowed in this context")
    })
}

/// The file type a `qualifier:` sets for the files after it.
#[derive(Clone, Copy, Debug, Default)]
struct Scope {
    kind: Option<FileKind>,
    form: Option<Form>,
    /// `pb`: the protobuf JSON interpretation.
    protobuf: bool,
    /// `auto`, `jsonschema`, `openapi`.
    interpretation: Option<Interpretation>,
    tags: SchemaTags,
}

/// Go's `strconv.ParseBool`.
fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Go's `cleanPatterns`: a cleaned path, keeping a leading `./` and the `:qualifier`.
fn clean_pattern(a: &str) -> String {
    let (p, suffix) = match a.rfind(['/', ':']) {
        Some(i) if a.as_bytes()[i] == b':' => a.split_at(i),
        _ => (a, ""),
    };
    if p.is_empty() {
        return a.to_owned();
    }
    let mut out: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| *l != "..") => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    let c = out.join("/");
    let c = if p.starts_with('/') {
        format!("/{c}")
    } else if p.starts_with("./") || p == "." {
        if c.is_empty() {
            ".".into()
        } else {
            format!("./{c}")
        }
    } else if c.is_empty() {
        ".".into()
    } else {
        c
    };
    format!("{c}{suffix}")
}

/// Go's `matchSegments` for `...` patterns.
fn match_segments(name: &str, segs: &[&str]) -> bool {
    let [first, mid @ .., last] = segs else {
        return segs.first().is_some_and(|s| *s == name);
    };
    let Some(rest) = name.strip_prefix(first) else {
        return false;
    };
    let Some(mut rest) = rest.strip_suffix(last) else {
        return false;
    };
    for s in mid {
        match rest.find(s) {
            Some(i) => rest = &rest[i + s.len()..],
            None => return false,
        }
    }
    true
}

/// Whether `v` is a bare major version (`v0`, `v12`): Go's `semver.Major(v) == v`.
fn is_major_version(v: &str) -> bool {
    v.strip_prefix('v').is_some_and(|d| {
        !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) && (d == "0" || !d.starts_with('0'))
    })
}

/// Go's `filetypes.SplitArgs`: package arguments, then file arguments (everything from the
/// first `qualifier:` on, and anything with a file extension).
pub(crate) fn split_args(args: &[String]) -> (Vec<&str>, Vec<&str>) {
    let mut pkgs = Vec::new();
    let mut files = Vec::new();
    let mut file_scope = false;
    for a in args {
        if a.ends_with(':') {
            file_scope = true;
            files.push(a.as_str());
        } else if !file_scope && is_package(a) {
            pkgs.push(a.as_str());
        } else {
            files.push(a.as_str());
        }
    }
    (pkgs, files)
}

/// Go's `filetypes.IsPackage`.
fn is_package(s: &str) -> bool {
    match s {
        "." | ".." => return true,
        "" | "-" => return false,
        _ => {}
    }
    let ip = ImportPath::parse(s);
    if ip.explicit {
        if ip.path.contains(':') || ip.path == "-" {
            return false;
        }
        if crate::attr::is_ident(&ip.qualifier) {
            return true;
        }
        return ip.path.contains('/');
    }
    if !ip.version.is_empty() {
        return !ip.version.contains('/');
    }
    extension(s).trim_start_matches('.').is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let a: Vec<String> = ["./x", "a.cue", "mod.com/y:z", "json:", "d.txt", "./w"]
            .map(String::from)
            .to_vec();
        let (p, f) = split_args(&a);
        assert_eq!(p, ["./x", "mod.com/y:z"]);
        assert_eq!(f, ["a.cue", "json:", "d.txt", "./w"]);
        assert!(match_segments("x/y/", &["x/", ""]));
        assert!(!match_segments("xy/", &["x/", ""]));
    }
}
