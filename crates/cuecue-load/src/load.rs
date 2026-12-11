//! Instances from command-line style arguments and import paths.

use std::fmt;

use cuecue_syntax::literal::{Unquoted, unquote};
use cuecue_syntax::{FileId, ParseResult, parse_file};

use crate::fs::FileSystem;

/// A parsed CUE file.
#[derive(Debug)]
pub struct File {
    /// Path in the filesystem.
    pub path: String,
    pub src: String,
    pub parsed: ParseResult,
    /// The package clause, if any.
    pub package: Option<String>,
    /// Import paths, as written.
    pub imports: Vec<String>,
}

/// The files of one package instance.
#[derive(Debug)]
pub struct Instance {
    /// The import path, or the argument the instance was loaded from.
    pub import_path: String,
    /// The package name (`_` for files without a package clause).
    pub package: String,
    pub files: Vec<File>,
}

/// A loading failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError(pub String);

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoadError {}

/// Loads instances from a filesystem, relative to a module root.
pub struct Loader<'a> {
    fs: &'a dyn FileSystem,
    /// The module root (the directory holding `cue.mod`), or `""`.
    root: String,
    /// The module path from `cue.mod/module.cue`, without a major version suffix.
    module: Option<String>,
}

impl fmt::Debug for Loader<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loader")
            .field("root", &self.root)
            .field("module", &self.module)
            .finish_non_exhaustive()
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

fn parent(dir: &str) -> Option<&str> {
    if dir.is_empty() {
        None
    } else {
        Some(dir.rsplit_once('/').map_or("", |(p, _)| p))
    }
}

/// Normalizes `./a/b` to `a/b` and `.` to the empty path.
fn clean(p: &str) -> String {
    p.split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn strip_version(p: &str) -> &str {
    p.split('@').next().unwrap_or(p)
}

impl<'a> Loader<'a> {
    /// A loader for the module containing directory `cwd` (or no module).
    pub fn new(fs: &'a dyn FileSystem, cwd: &str) -> Loader<'a> {
        let mut dir = Some(clean(cwd));
        while let Some(d) = dir {
            let m = join(&d, "cue.mod");
            if fs.is_dir(&m) || fs.is_file(&m) {
                let module = fs
                    .read_file(&join(&m, "module.cue"))
                    .ok()
                    .and_then(|s| module_path(&s));
                return Loader {
                    fs,
                    root: d,
                    module,
                };
            }
            dir = parent(&d).map(str::to_owned);
        }
        Loader {
            fs,
            root: String::new(),
            module: None,
        }
    }

    /// Loads the instances named by positional `cue` arguments: `.cue` files (one instance),
    /// directories (`.`, `./x`, `./x:pkg`) and import paths. No arguments means `.`.
    pub fn load_args(&self, args: &[String]) -> Result<Vec<Instance>, LoadError> {
        let (files, others): (Vec<&String>, Vec<&String>) =
            args.iter().partition(|a| a.ends_with(".cue"));
        let mut out = Vec::new();
        for a in &others {
            if a.ends_with("/...") || a.as_str() == "..." {
                return Err(LoadError(format!("unsupported argument {a}")));
            }
            if a.contains(':') && !a.starts_with('.') && !a.contains('/') || has_data_ext(a) {
                return Err(LoadError(format!("unsupported data argument {a}")));
            }
            let (p, qual) = match a.split_once(':') {
                Some((p, q)) => (p, Some(q)),
                None => (a.as_str(), None),
            };
            if p == "." || p.starts_with("./") || p.starts_with("../") {
                out.push(self.load_dir(&clean(p), qual, a, true)?);
            } else {
                out.push(self.load_import(a)?);
            }
        }
        if !files.is_empty() {
            let mut fs = Vec::new();
            for f in &files {
                fs.push(self.parse(&clean(f))?);
            }
            let pkg = single_package(&fs, ".")?;
            out.push(Instance {
                import_path: String::new(),
                package: pkg,
                files: fs,
            });
        }
        if args.is_empty() {
            out.push(self.load_dir("", None, ".", true)?);
        }
        Ok(out)
    }

    /// Loads an imported package (not a builtin one).
    pub fn load_import(&self, path: &str) -> Result<Instance, LoadError> {
        let (base, qual) = match path.split_once(':') {
            Some((b, q)) => (b, Some(q)),
            None => (path, None),
        };
        let base = strip_version(base);
        let last = base.rsplit('/').next().unwrap_or(base);
        let want = qual.unwrap_or(last);
        let mut dirs = Vec::new();
        if let Some(m) = &self.module {
            if base == m {
                dirs.push(self.root.clone());
            } else if let Some(rel) = base.strip_prefix(&format!("{m}/")) {
                dirs.push(join(&self.root, rel));
            }
        }
        for sub in ["cue.mod/pkg", "cue.mod/gen", "cue.mod/usr"] {
            dirs.push(join(&join(&self.root, sub), base));
        }
        let mut found = Vec::new();
        for d in &dirs {
            if self.fs.is_dir(d) {
                let local = d == &self.root || !d.contains("cue.mod/");
                let mut inst = self.load_dir(d, Some(want), path, local)?;
                if inst.files.is_empty() && qual.is_none() {
                    inst = self.load_dir(d, None, path, local)?;
                }
                found.extend(inst.files);
            }
        }
        if found.is_empty() {
            return Err(LoadError(format!("cannot find package \"{path}\"")));
        }
        let package = found[0].package.clone().unwrap_or_else(|| want.to_owned());
        Ok(Instance {
            import_path: path.to_owned(),
            package,
            files: found,
        })
    }

    fn parse(&self, path: &str) -> Result<File, LoadError> {
        let src = self
            .fs
            .read_file(path)
            .map_err(|e| LoadError(format!("open {path}: {e}")))?;
        let parsed = parse_file(&src, FileId(0));
        let ast = &parsed.ast;
        let package = ast.file.package.map(|id| ast.name(id.name).to_owned());
        let imports = ast[ast.file.imports]
            .iter()
            .filter_map(|s| {
                unquote(s.path.text(&src))
                    .ok()
                    .and_then(|u: Unquoted| u.into_string().ok())
            })
            .collect();
        Ok(File {
            path: path.to_owned(),
            src,
            parsed,
            package,
            imports,
        })
    }

    fn cue_files(&self, dir: &str) -> Result<Vec<File>, LoadError> {
        let entries = self
            .fs
            .read_dir(dir)
            .map_err(|e| LoadError(format!("cannot read {dir}: {e}")))?;
        let mut out = Vec::new();
        for e in entries {
            if e.is_dir
                || !e.name.ends_with(".cue")
                || e.name.starts_with('.')
                || e.name.starts_with('_')
            {
                continue;
            }
            out.push(self.parse(&join(dir, &e.name))?);
        }
        Ok(out)
    }

    /// The package in `dir` (`want`, or the only one), plus same-package files of the
    /// ancestor directories up to the module root when `ancestors` is set.
    fn load_dir(
        &self,
        dir: &str,
        want: Option<&str>,
        arg: &str,
        ancestors: bool,
    ) -> Result<Instance, LoadError> {
        let files = self.cue_files(dir)?;
        let name = if let Some(w) = want {
            w.to_owned()
        } else {
            if files.is_empty() {
                return Err(LoadError(format!("no CUE files in {arg}")));
            }
            single_package(&files, arg)?
        };
        let mut picked: Vec<File> = files
            .into_iter()
            .filter(|f| f.package.as_deref().unwrap_or("_") == name)
            .collect();
        if ancestors && dir != self.root && dir.starts_with(&self.root) {
            let mut up = Vec::new();
            let mut d = parent(dir);
            while let Some(p) = d {
                if !p.starts_with(&self.root) {
                    break;
                }
                let fs: Vec<File> = self
                    .cue_files(p)?
                    .into_iter()
                    .filter(|f| f.package.as_deref() == Some(name.as_str()))
                    .collect();
                up.push(fs);
                if p == self.root {
                    break;
                }
                d = parent(p);
            }
            let mut all: Vec<File> = up.into_iter().rev().flatten().collect();
            all.append(&mut picked);
            picked = all;
        }
        Ok(Instance {
            import_path: arg.to_owned(),
            package: name,
            files: picked,
        })
    }
}

fn has_data_ext(a: &str) -> bool {
    [
        ".json",
        ".yaml",
        ".yml",
        ".jsonl",
        ".toml",
        ".textproto",
        ".xml",
        ".ini",
    ]
    .iter()
    .any(|e| a.ends_with(e))
}

/// The package shared by `files`; files without a package clause are `_`.
fn single_package(files: &[File], dir: &str) -> Result<String, LoadError> {
    let mut first: Option<(&str, &str)> = None;
    for f in files {
        let Some(p) = f.package.as_deref() else {
            continue;
        };
        match first {
            None => first = Some((p, &f.path)),
            Some((q, qf)) if q != p => {
                let base = |s: &str| s.rsplit('/').next().unwrap_or(s).to_owned();
                return Err(LoadError(format!(
                    "found packages \"{q}\" ({}) and \"{p}\" ({}) in \"{dir}\"",
                    base(qf),
                    base(&f.path)
                )));
            }
            _ => {}
        }
    }
    Ok(first.map_or("_", |(p, _)| p).to_owned())
}

/// The `module:` path of a `module.cue`, without its major version suffix.
fn module_path(src: &str) -> Option<String> {
    for line in src.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("module:") {
            let s = rest.trim().trim_matches('"');
            return Some(strip_version(s).to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::MemFs;

    fn fs(files: &[(&str, &str)]) -> MemFs {
        files
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    #[test]
    fn dir_package_with_ancestors_and_imports() {
        let fs = fs(&[
            ("cue.mod/module.cue", "module: \"mod.com@v0\"\n"),
            ("root.cue", "package p\nr: 1"),
            ("other.cue", "package q\nq: 1"),
            ("x/a.cue", "package p\nimport \"mod.com/y\"\na: y.b"),
            ("y/b.cue", "package y\nb: 1"),
            ("cue.mod/pkg/ext.org/z/z.cue", "package z\nz: 1"),
        ]);
        let l = Loader::new(&fs, "");
        let inst = l.load_args(&["./x".into()]).unwrap();
        let paths: Vec<_> = inst[0].files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["root.cue", "x/a.cue"]);
        assert_eq!(inst[0].files[1].imports, ["mod.com/y"]);
        assert_eq!(l.load_import("mod.com/y").unwrap().package, "y");
        assert_eq!(l.load_import("ext.org/z").unwrap().files.len(), 1);
        assert!(l.load_args(&[".".into()]).is_err());
        assert_eq!(l.load_args(&[".:q".into()]).unwrap()[0].files.len(), 1);
    }

    #[test]
    fn file_args() {
        let fs = fs(&[("a.cue", "a: 1"), ("b.cue", "package b\nb: 1")]);
        let l = Loader::new(&fs, "");
        let inst = l.load_args(&["a.cue".into(), "b.cue".into()]).unwrap();
        assert_eq!(inst[0].files.len(), 2);
        assert_eq!(inst[0].package, "b");
    }
}
