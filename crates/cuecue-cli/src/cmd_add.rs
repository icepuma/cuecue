//! `cue add` (Go's `cmd/cue/cmd/add.go`): appends standard input to many files at once.

mod instance;
mod syntax;

use std::collections::{HashMap, HashSet};
use std::io::Read as _;

use clap::Args;
use cuecue::{Instance, LoadConfig, LoadError, Loader, OsFs};
use cuecue_format::FormatOptions;
use cuecue_load::ErrorKind;

use crate::input::Env;
use crate::{Fail, Result};

#[derive(Args, Debug)]
pub(crate) struct AddArgs {
    args: Vec<String>,
    /// text executed as Go template with instance info
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    list: Option<bool>,
    /// only run simulation
    #[arg(short = 'n', long = "dry-run", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    dry_run: Option<bool>,
    /// package to append to
    #[arg(short = 'p', long = "package", default_value = "")]
    package: String,
    /// fallback language version for input outside a module (for example, v0.17.0)
    #[arg(long = "language-version")]
    language_version: Option<String>,
}

/// A loaded instance (Go's `*build.Instance`): what loaded, with its error.
struct Build {
    /// An unresolved import still has a path. Empty directories retain the local module.
    unresolved: String,
    module: Option<std::sync::Arc<cuecue_load::Module>>,
    inst: Option<Instance>,
    err: Option<LoadError>,
    /// Go's `PkgName`: an import path that fails to load still names its package by its
    /// qualifier (`loader.newInstance`).
    pkg_name: String,
    /// Go's `TargetLanguageVersion`: the module's language version, else the flag's.
    target: Option<String>,
}

/// Go's `getBuild` with its cache.
struct Builds<'a> {
    env: &'a Env,
    lang: Option<String>,
    cache: HashMap<String, Build>,
    /// The first error of a language version that cannot apply to the files to append to,
    /// which stops the command before any write.
    version_err: Option<LoadError>,
}

impl Builds<'_> {
    fn get(&mut self, path: &str) -> &mut Build {
        let slot = match self.cache.entry(path.to_owned()) {
            std::collections::hash_map::Entry::Occupied(e) => return e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e,
        };
        let mut cfg = LoadConfig::new(self.env.cwd.clone());
        cfg.language_version.clone_from(&self.lang);
        let fs = OsFs::new(&self.env.root);
        let deps = crate::deps::Deps::new(&self.env.root, &self.env.root.join(&self.env.cwd)).ok();
        let mut loader = Loader::with_config(&fs, cfg);
        if let Some(d) = &deps {
            loader = loader.with_resolver(d);
        }
        let target = loader
            .module()
            .and_then(|m| m.language_version.clone())
            .or_else(|| self.lang.clone());
        let b = match loader.load_each(&[path.to_owned()]) {
            Ok(mut v) if !v.is_empty() => {
                let (inst, err) = v.swap_remove(0);
                Build {
                    unresolved: String::new(),
                    module: inst.module.clone(),
                    target: inst.language_version.clone().or(target),
                    pkg_name: inst.package.clone(),
                    inst: Some(inst),
                    err,
                }
            }
            r => {
                let local = path == "."
                    || path == ".."
                    || path.starts_with("./")
                    || path.starts_with("../");
                Build {
                    unresolved: if local {
                        String::new()
                    } else {
                        path.to_owned()
                    },
                    module: if local {
                        loader.module().cloned()
                    } else {
                        None
                    },
                    inst: None,
                    err: r.err(),
                    pkg_name: if local {
                        String::new()
                    } else {
                        cuecue_registry::ImportPath::parse(path).qualifier
                    },
                    target: if local { target } else { None },
                }
            }
        };
        if self.version_err.is_none()
            && let Some(e) = b
                .err
                .as_ref()
                .filter(|e| e.kind() == ErrorKind::LanguageVersion)
        {
            self.version_err = Some(e.clone());
        }
        slot.insert(b)
    }
}

/// A file to append to (Go's `fileInfo`).
struct FileInfo {
    filename: String,
    build_arg: String,
    contents: String,
    /// The original package. A new file is checked separately after the append.
    build_key: String,
}

/// A file's contents before the append, to restore if a later step fails (Go's
/// `originalFile`). As in Go, a file that did not exist is recorded without its name.
#[derive(Default)]
struct Original {
    filename: String,
    contents: Vec<u8>,
}

/// Go's `runAdd`.
pub(crate) fn add(a: &AddArgs) -> Result<()> {
    let mut originals = Vec::new();
    let r = run(a, &mut originals);
    if r.is_err() {
        for o in &originals {
            if let Err(e) = restore(o) {
                eprintln!("Error restoring file:  {e}");
            }
        }
    }
    r
}

/// Go's `originalFile.restore`. As in Go, an empty original is removed rather than restored.
fn restore(o: &Original) -> std::result::Result<(), String> {
    let (op, r) = if o.contents.is_empty() {
        ("remove", std::fs::remove_file(&o.filename))
    } else {
        ("open", std::fs::write(&o.filename, &o.contents))
    };
    r.map_err(|e| format!("{op} {}: {}", o.filename, crate::cmd_fix::io_why(&e)))
}

fn run(a: &AddArgs, originals: &mut Vec<Original>) -> Result<()> {
    let env = Env::new()?;
    let lang = crate::cmd_exp::language_version(a.language_version.as_deref())?;
    let mut builds = Builds {
        env: &env,
        lang,
        cache: HashMap::new(),
        version_err: None,
    };
    let list = a.list.unwrap_or(false);

    // The files to append to.
    let mut todo: Vec<FileInfo> = Vec::new();
    let mut done = HashSet::new();
    for arg in &a.args {
        let (dir, base) = match arg.rfind('/') {
            Some(i) => (&arg[..=i], &arg[i + 1..]),
            None => ("", arg.as_str()),
        };
        let dir = clean(dir);
        if !crate::tool::valid_pattern(&dir) {
            return Err(Fail::new("syntax error in pattern"));
        }
        for m in crate::tool::glob_files(&dir) {
            if !std::fs::metadata(&m).is_ok_and(|md| md.is_dir()) {
                continue;
            }
            let file = clean(&format!("{m}/{base}"));
            if !done.insert(file.clone()) {
                continue;
            }
            if file.starts_with("pkg/") || file.contains("/pkg/") {
                continue;
            }
            let fi = init_file(a, &file, &mut builds)
                .map_err(|e| Fail::new(format!("init file: {}", e.msg)))?;
            todo.push(fi);
        }
    }
    if let Some(e) = builds.version_err.take() {
        return Err(Fail::new(e.to_string()));
    }

    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| Fail::new(format!("read /dev/stdin: {e}")))?;
    let template = list
        .then(|| cuecue_stdlib::template::Template::parse("append", &text))
        .transpose()
        .map_err(|e| Fail::new(e.to_string()))?;
    let mut views = HashMap::new();
    for fi in &mut todo {
        if let Some(t) = &template {
            let view = views
                .entry(fi.build_key.clone())
                .or_insert_with(|| instance::view(&env, &builds.cache[&fi.build_key]));
            let result = t
                .execute_with(&view.data, &|i| view.reference(i))
                .map_err(|e| Fail::new(e.to_string()))?;
            fi.contents.push_str(&result);
        } else {
            fi.contents.push_str(&text);
        }
    }

    if a.dry_run.unwrap_or(false) {
        let mut out = String::new();
        for fi in &todo {
            out.push_str("--- ");
            out.push_str(&fi.filename);
            out.push('\n');
            out.push_str(&fi.contents);
        }
        return crate::output::stdout(&out);
    }

    for fi in &todo {
        originals.push(append_and_check(fi, &builds.cache[&fi.build_key])?);
    }

    // Verify the resulting builds.
    for fi in &todo {
        builds.cache.clear();
        let b = builds.get(&fi.build_arg);
        if let Some(e) = &b.err {
            return Err(Fail::new(e.to_string()));
        }
        let Some(inst) = &b.inst else {
            continue;
        };
        let mut ctx = cuecue::Context::new();
        let v = ctx.build(inst).map_err(|e| Fail::new(e.to_string()))?;
        if ctx.validate(v, false).is_err() {
            // As Go: the build's error is returned, which is none, so a validation
            // failure ends the check without an error and the files stay as appended.
            return Ok(());
        }
    }
    Ok(())
}

/// Go's `initFile`.
fn init_file(a: &AddArgs, file: &str, builds: &mut Builds<'_>) -> Result<FileInfo> {
    let dir = parent(file);
    let pkg = a.package.as_str();
    match std::fs::metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let build = builds.get(&dir);
            let pkg = if pkg.is_empty() {
                build.pkg_name.clone()
            } else {
                // Go sets the package of the build and drops its error.
                if let Some(i) = &mut build.inst {
                    pkg.clone_into(&mut i.package);
                }
                build.err = None;
                pkg.clone_into(&mut build.pkg_name);
                pkg.to_owned()
            };
            if pkg.is_empty() {
                return Err(Fail::new("must specify package using -p for new files"));
            }
            Ok(FileInfo {
                filename: file.to_owned(),
                build_arg: file.to_owned(),
                contents: format!("package {pkg}\n\n"),
                build_key: dir,
            })
        }
        Err(e) => Err(Fail::new(format!(
            "stat {file}: {}",
            crate::cmd_fix::io_why(&e)
        ))),
        Ok(md) if md.is_dir() => Err(Fail::new(format!("cannot append to directory {file}"))),
        Ok(_) => {
            // Only the package clause: this parse selects the instance, so the language
            // version to read the rest of the file at is not known yet.
            let src = std::fs::read_to_string(file)
                .map_err(|e| Fail::new(format!("open {file}: {}", crate::cmd_fix::io_why(&e))))?;
            let opts = cuecue_syntax::ParseOptions::default().with_package_clause_only();
            let r = cuecue_syntax::parse_file_with(&src, cuecue_syntax::FileId(0), &opts);
            if let Some(d) = r.diagnostics.first() {
                return Err(Fail::new(d.message.clone()));
            }
            let name = r
                .ast
                .file
                .package
                .map(|p| r.ast.name(p.name))
                .filter(|n| *n != "_")
                .unwrap_or_default();
            if name.is_empty() {
                if !pkg.is_empty() {
                    return Err(Fail::new(format!(
                        "file {file} has no package clause but package {pkg} requested"
                    )));
                }
                builds.get(file);
                Ok(FileInfo {
                    filename: file.to_owned(),
                    build_arg: file.to_owned(),
                    contents: String::new(),
                    build_key: file.to_owned(),
                })
            } else {
                if !pkg.is_empty() && name != pkg {
                    return Err(Fail::new(format!(
                        "package mismatch ({name} vs {pkg}) for file {file}"
                    )));
                }
                builds.get(&dir);
                Ok(FileInfo {
                    filename: file.to_owned(),
                    build_arg: dir.clone(),
                    contents: String::new(),
                    build_key: dir,
                })
            }
        }
    }
}

/// Go's `fileInfo.appendAndCheck`: appends to the file and formats it at its target
/// language version.
fn append_and_check(fi: &FileInfo, build: &Build) -> Result<Original> {
    let mut o = Original::default();
    let mut b = match std::fs::read(&fi.filename) {
        Ok(b) => {
            fi.filename.clone_into(&mut o.filename);
            o.contents.clone_from(&b);
            b
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            return Err(Fail::new(format!(
                "open {}: {}",
                fi.filename,
                crate::cmd_fix::io_why(&e)
            )));
        }
    };
    if !b.ends_with(b"\n") {
        b.push(b'\n');
    }
    b.extend_from_slice(fi.contents.as_bytes());
    let src = String::from_utf8_lossy(&b);
    // Go's `format.Source`: a syntax error is reported as `parse: ` and the first error.
    let mut popts = cuecue_syntax::ParseOptions::default();
    if let Some(v) = &build.target {
        popts = popts.with_version(v.clone());
    }
    let r = cuecue_syntax::parse_file_with(&src, cuecue_syntax::FileId(0), &popts);
    if let Some(d) = r.diagnostics.first() {
        return Err(Fail::new(format!("parse: {}", d.message)));
    }
    let opts = FormatOptions {
        language_version: build.target.clone(),
        ..FormatOptions::default()
    };
    let out = cuecue_format::format_source(&src, &opts).map_err(|e| Fail::new(e.to_string()))?;
    if let Err(e) = std::fs::write(&fi.filename, out) {
        let _ = restore(&o);
        return Err(Fail::new(format!(
            "open {}: {}",
            fi.filename,
            crate::cmd_fix::io_why(&e)
        )));
    }
    Ok(o)
}

/// Go's `filepath.Dir`.
fn parent(p: &str) -> String {
    match p.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(i) => clean(&p[..i]),
        None => ".".to_owned(),
    }
}

fn clean(p: &str) -> String {
    cuecue_stdlib::text::path::clean(p, cuecue_stdlib::text::path::Os::Unix)
}

#[cfg(test)]
mod tests {
    #[test]
    fn clean() {
        for (p, want) in [
            ("", "."),
            ("./", "."),
            ("a/./b/", "a/b"),
            ("a/../..", ".."),
            ("/../a", "/a"),
            ("a//b", "a/b"),
        ] {
            assert_eq!(super::clean(p), want, "{p}");
        }
    }
}
