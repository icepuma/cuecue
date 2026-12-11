//! `cue mod init|tidy|get|edit` on top of `cuecue-registry`.

use std::path::{Path, PathBuf};

use clap::Subcommand;
use cuecue_registry::{Dep, LANGUAGE_VERSION, ModFile, ModuleCache, check_path};

use crate::{Fail, Result};

mod mirror;
mod publish;
mod registry;
mod rename;
pub(crate) use rename::pkg_is_underneath;
mod upgrade;
mod vcs;

#[derive(Subcommand, Debug)]
pub(crate) enum ModCmd {
    /// initialize new module in current directory
    Init {
        module: Option<String>,
        #[arg(short = 'f', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        force: Option<bool>,
        #[arg(long = "language-version", default_value = "current")]
        language_version: String,
        #[arg(long)]
        source: Option<String>,
    },
    /// download and tidy module dependencies
    Tidy {
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        check: Option<bool>,
        #[arg(long = "local-only", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        local_only: Option<bool>,
    },
    /// add and upgrade module dependencies
    Get { versions: Vec<String> },
    /// Show how a module path resolves to a registry
    Resolve {
        modules: Vec<String>,
        /// resolve all dependencies in the current module
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        deps: Option<bool>,
    },
    /// fix a legacy cue.mod/module.cue file
    Fix,
    /// upgrade the module to a new language version
    Upgrade {
        version: String,
        /// write the files that converted and bump the version even when some file could not be converted
        #[arg(short = 'f', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        force: Option<bool>,
    },
    /// mirror module content between registries
    Mirror {
        modules: Vec<String>,
        /// only run simulation
        #[arg(short = 'n', long = "dry-run", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        dry_run: Option<bool>,
        /// do not copy module dependencies
        #[arg(long = "no-deps", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        no_deps: Option<bool>,
        #[arg(
            long,
            default_value = "",
            help = "source registry (defaults to $CUE_REGISTRY)"
        )]
        from: String,
        #[arg(
            long,
            default_value = "",
            help = "destination registry (defaults to $CUE_REGISTRY)"
        )]
        to: String,
        /// copy all available versions of the specified modules
        #[arg(short = 'a', long = "all-versions", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        all_versions: Option<bool>,
        /// mirror the current main module's dependency modules by default
        #[arg(short = 'm', long = "mod", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        use_mod: Option<bool>,
    },
    /// publish the current module to a registry
    Publish {
        version: String,
        /// only run simulation
        #[arg(short = 'n', long = "dry-run", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        dry_run: Option<bool>,
        /// print verbose information in JSON format (implies --dry-run)
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        json: Option<bool>,
        /// write module contents to specified directory in OCI Image Layout format (implies --dry-run)
        #[arg(long)]
        out: Option<String>,
    },
    /// start a local in-memory module registry
    Registry {
        #[arg(value_name = "listen-address")]
        addr: Option<String>,
    },
    /// rename the current module
    Rename { new_module_path: String },
    /// edit cue.mod/module.cue
    Edit {
        #[arg(long = "drop-require")]
        drop_require: Vec<String>,
        #[arg(long)]
        require: Vec<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long = "drop-source", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        drop_source: Option<bool>,
        #[arg(long = "language-version")]
        language_version: Option<String>,
        #[arg(long)]
        module: Option<String>,
        #[arg(long)]
        replace: Vec<String>,
        #[arg(long = "drop-replace")]
        drop_replace: Vec<String>,
    },
}

fn err(e: impl std::fmt::Display) -> Fail {
    Fail::new(e.to_string())
}

/// Go's `suggestModCommand`: point at `cue mod fix` or `cue mod tidy` where they would help.
pub(crate) fn suggest(e: cuecue_registry::Error) -> Fail {
    use cuecue_registry::Error;
    match e {
        Error::ModFile { reason, .. } if reason == "no language version declared in module.cue" => {
            Fail::new(format!("{reason}; run 'cue mod fix'"))
        }
        Error::NotTidy { reason: None } => Fail::new("module is not tidy, use 'cue mod tidy'"),
        Error::NotTidy { reason: Some(r) } => {
            Fail::new(format!("module is not tidy, use 'cue mod tidy': {r}"))
        }
        e => err(e),
    }
}

/// The directory holding `cue.mod`, searching up from the working directory.
fn module_root() -> Result<PathBuf> {
    let cwd = crate::input::getwd().map_err(err)?;
    // Inside `cue.mod`, except its `pkg`, `usr` and `gen` trees (Go `modpkgload.InsideCueMod`).
    let parts: Vec<_> = cwd
        .components()
        .map(std::path::Component::as_os_str)
        .collect();
    if let Some(i) = parts.iter().rposition(|p| *p == "cue.mod")
        && !parts
            .get(i + 1)
            .is_some_and(|n| ["pkg", "usr", "gen"].iter().any(|x| n == x))
    {
        return Err(Fail::new(
            "cannot run this command inside the cue.mod directory",
        ));
    }
    cwd.ancestors()
        .find(|d| d.join("cue.mod").is_dir())
        .map(Path::to_path_buf)
        .ok_or_else(|| Fail::new("no CUE module found; to create one, run 'cue mod init'"))
}

fn module_file(root: &Path) -> PathBuf {
    root.join("cue.mod").join("module.cue")
}

fn read(root: &Path) -> Result<ModFile> {
    let p = module_file(root);
    let data = std::fs::read(&p).map_err(err)?;
    ModFile::parse_non_strict(&data, "cue.mod/module.cue").map_err(err)
}

fn write(root: &Path, mf: &ModFile) -> Result<()> {
    write_if_changed(&module_file(root), &mf.format())
}

/// Go's `writeFileIfChanged`: a file whose content would not change is left alone, so its
/// modification time stays.
fn write_if_changed(path: &Path, data: &str) -> Result<()> {
    match std::fs::read(path) {
        Ok(old) if old == data.as_bytes() => Ok(()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(err(e)),
        _ => std::fs::write(path, data).map_err(err),
    }
}

/// Resolves and checks a `--language-version` value.
fn language(v: &str) -> Result<String> {
    use cuecue_registry::semver;
    use std::cmp::Ordering;
    if v == "current" {
        return Ok(LANGUAGE_VERSION.to_owned());
    }
    if !semver::is_valid(v) {
        return Err(Fail::new(format!(
            "language version {v:?} is not a valid semantic version"
        )));
    }
    if semver::compare(v, "v0.8.0-alpha.0") == Ordering::Less {
        return Err(Fail::new(format!(
            "language version {v:?} is too early for module.cue schema (earliest allowed is v0.8.0-alpha.0)"
        )));
    }
    if semver::compare(v, LANGUAGE_VERSION) == Ordering::Greater {
        return Err(Fail::new(format!(
            "language version {v:?} may not be after current language version {LANGUAGE_VERSION}"
        )));
    }
    Ok(v.to_owned())
}

/// Checks a module path, which may carry only a major version (`@v1`).
fn module_path(m: &str) -> Result<()> {
    let (p, v) = m.split_once('@').unwrap_or((m, ""));
    check_path(p).map_err(err)?;
    let major = v
        .strip_prefix('v')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
    if !v.is_empty() && !major {
        return Err(Fail::new(format!(
            "malformed module path {m:?}: path can contain major version only"
        )));
    }
    Ok(())
}

/// Validates a module file the way it will be read back.
fn validate(mf: &ModFile) -> Result<()> {
    ModFile::parse_non_strict(mf.format().as_bytes(), "module.cue")
        .map(|_| ())
        .map_err(|e| match e {
            cuecue_registry::Error::ModFile { reason, .. } => Fail::new(format!(
                "invalid module file: {}",
                reason
                    .strip_prefix("invalid module file value: ")
                    .unwrap_or(&reason)
            )),
            e => err(e),
        })
}

fn source_kind(s: &str) -> Result<String> {
    match s {
        "self" | "git" => Ok(s.to_owned()),
        _ => Err(Fail::new(format!("unrecognized source kind {s:?}"))),
    }
}

/// `cue mod resolve` (Go's `runModResolve`): the OCI reference each module resolves to,
/// worked out lexically from `$CUE_REGISTRY`.
fn resolve(modules: &[String], deps: bool) -> Result<()> {
    use std::io::Write as _;
    let resolver = cuecue_registry::Resolver::from_cue_registry(
        &std::env::var("CUE_REGISTRY").unwrap_or_default(),
    )
    .map_err(err)?;
    // `resolveModuleToRegistry`: `host/repository[:tag]`, the tag only for a version.
    let reference = |mpath: &str, vers: &str, arg: &str| -> Result<String> {
        let loc = resolver
            .resolve(mpath, vers)
            .ok_or_else(|| Fail::new(format!("no registry found for module {arg:?}")))?;
        let mut r = format!("{}/{}", loc.host, loc.repository);
        if !vers.is_empty() {
            r = format!("{r}:{}", loc.tag);
        }
        Ok(r)
    };
    let mut out = std::io::stdout().lock();
    if deps {
        if !modules.is_empty() {
            return Err(Fail::new(
                "cannot specify module arguments with --deps flag",
            ));
        }
        let mf = read(&module_root()?)?;
        let mut failed = false;
        for (mod_path, dep) in &mf.deps {
            let mpath = mod_path
                .split_once('@')
                .map_or(mod_path.as_str(), |(p, _)| p);
            match reference(mpath, &dep.version, mod_path) {
                Ok(r) => {
                    let _ = writeln!(out, "{mod_path}: {r}");
                }
                Err(e) => {
                    eprintln!("{mod_path}: {}", e.msg);
                    failed = true;
                }
            }
        }
        return if failed { Err(Fail::new("")) } else { Ok(()) };
    }
    let dot = [".".to_owned()];
    let modules = if modules.is_empty() {
        &dot[..]
    } else {
        modules
    };
    let mut mf = None;
    for arg in modules {
        let arg = if arg == "." {
            if mf.is_none() {
                mf = Some(read(&module_root()?)?);
            }
            mf.as_ref().map_or_else(String::new, |m| m.module.clone())
        } else {
            arg.clone()
        };
        let (mpath, vers) = if let Some((p, v)) = arg.split_once('@') {
            cuecue_registry::Version::parse(&arg)
                .map_err(|e| Fail::new(format!("invalid module path: {e}")))?;
            (p, v)
        } else {
            cuecue_registry::check_path_without_version(&arg)
                .map_err(|e| Fail::new(format!("invalid module path: {e}")))?;
            (arg.as_str(), "")
        };
        let r = reference(mpath, vers, &arg)?;
        let _ = writeln!(out, "{r}");
    }
    Ok(())
}

/// `cue mod fix` (Go's `runModFix`): rewrites a legacy module file, leaving an already valid
/// one untouched when formatting would not change it.
fn fix() -> Result<()> {
    let path = module_file(&module_root()?);
    let data = std::fs::read(&path).map_err(err)?;
    let mf = ModFile::fix_legacy(&data, &path.display().to_string()).map_err(err)?;
    let new = mf.format();
    if new.as_bytes() == data {
        return Ok(());
    }
    std::fs::write(&path, new).map_err(err)
}

pub(crate) fn run(cmd: &ModCmd) -> Result<()> {
    match cmd {
        ModCmd::Fix => fix(),
        ModCmd::Upgrade { version, force } => upgrade::upgrade(version, force.unwrap_or(false)),
        ModCmd::Mirror {
            modules,
            dry_run,
            no_deps,
            from,
            to,
            all_versions,
            use_mod,
        } => mirror::mirror(
            modules,
            &mirror::Flags {
                dry_run: dry_run.unwrap_or(false),
                no_deps: no_deps.unwrap_or(false),
                from,
                to,
                all_versions: all_versions.unwrap_or(false),
                use_mod: use_mod.unwrap_or(false),
            },
        ),
        ModCmd::Publish {
            version,
            dry_run,
            json,
            out,
        } => publish::publish(
            version,
            &publish::Flags {
                dry_run: dry_run.unwrap_or(false),
                json: json.unwrap_or(false),
                out: out.as_deref(),
            },
        ),
        ModCmd::Registry { addr } => registry::registry(addr.as_deref()),
        ModCmd::Rename { new_module_path } => rename::rename(new_module_path),
        ModCmd::Resolve { modules, deps } => resolve(modules, deps.unwrap_or(false)),
        ModCmd::Init {
            module,
            force,
            language_version,
            source,
        } => {
            let _ = force;
            let m = module.clone().unwrap_or_else(|| "cue.example".to_owned());
            module_path(&m)?;
            let dir = Path::new("cue.mod");
            if dir.exists() {
                return Err(Fail::new("cue.mod already exists"));
            }
            let mf = ModFile {
                module: m,
                language: Some(language(language_version)?),
                source: source.as_deref().map(source_kind).transpose()?,
                ..ModFile::default()
            };
            validate(&mf)?;
            std::fs::create_dir_all(dir).map_err(err)?;
            std::fs::write(dir.join("module.cue"), mf.format()).map_err(err)
        }
        ModCmd::Tidy { check, local_only } => {
            let local_only = local_only.unwrap_or(false);
            let root = module_root()?;
            let cache = ModuleCache::lazy_from_env().map_err(err)?;
            if check.unwrap_or(false) {
                return cuecue_registry::check_tidy(&cache, &root, local_only).map_err(suggest);
            }
            let res = cuecue_registry::tidy(&cache, &root, local_only).map_err(suggest)?;
            if let Some(mf) = &res.module {
                write(&root, mf)?;
            }
            let local_path = root.join("cue.mod/local-module.cue");
            match &res.local {
                // local-module.cue omits what module.cue (as written) already says.
                Some(local) => {
                    let base = match res.module {
                        Some(m) => m,
                        None => read(&root)?,
                    };
                    write_if_changed(&local_path, &local.format_local(&base))
                }
                // No module replaces remain: the file serves no purpose.
                None => match std::fs::remove_file(&local_path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(err(e)),
                    _ => Ok(()),
                },
            }
        }
        ModCmd::Get { versions } => {
            let root = module_root()?;
            let cache = ModuleCache::from_env().map_err(err)?;
            let vs: Vec<&str> = versions.iter().map(String::as_str).collect();
            let mf = cuecue_registry::get(&cache, &root, &vs).map_err(suggest)?;
            write(&root, &mf)
        }
        ModCmd::Edit {
            drop_require,
            require,
            source,
            drop_source,
            language_version,
            module,
            replace,
            drop_replace,
        } => {
            let replaces = replace_edits(replace, drop_replace)?;
            let root = module_root()?;
            let mut mf = read(&root)?;
            if let Some(m) = module {
                module_path(m)?;
                mf.module.clone_from(m);
            }
            if let Some(v) = language_version {
                mf.language = Some(language(v).map_err(|e| {
                    Fail::new(format!(
                        "invalid argument {v:?} for \"--language-version\" flag: {}",
                        e.msg
                    ))
                })?);
            }
            if let Some(s) = source {
                mf.source = Some(source_kind(s)?);
            }
            if drop_source.unwrap_or(false) {
                mf.source = None;
            }
            for r in require {
                let v = cuecue_registry::Version::parse(r).map_err(|_| {
                    Fail::new(format!(
                        "invalid argument {r:?} for \"--require\" flag: invalid module path@version {r:?}"
                    ))
                })?;
                mf.deps.insert(
                    v.path().to_owned(),
                    Dep {
                        version: v.version().to_owned(),
                        ..Dep::default()
                    },
                );
            }
            for r in drop_require {
                let key = if r.contains('@') {
                    r.clone()
                } else {
                    format!("{r}@v0")
                };
                mf.deps.remove(&key);
            }
            validate(&mf)?;
            write(&root, &mf)?;
            if replaces.is_empty() {
                return Ok(());
            }
            edit_local(&root, &mf, &replaces)
        }
    }
}

/// A `--replace` (module path, replacement) or `--drop-replace` (module path, `None`) edit.
type ReplaceEdit = (String, Option<String>);

/// Go's `flagReplace` and `flagDropReplace` argument checks.
fn replace_edits(replace: &[String], drop_replace: &[String]) -> Result<Vec<ReplaceEdit>> {
    let flag_err = |flag: &str, a: &str, e: &dyn std::fmt::Display| {
        Fail::new(format!("invalid argument {a:?} for \"--{flag}\" flag: {e}"))
    };
    let mut out = Vec::new();
    for a in replace {
        let Some((old, repl)) = a.split_once('=') else {
            return Err(flag_err(
                "replace",
                a,
                &format!("invalid replace {a:?}: missing '=' (want path@majorversion=replacement)"),
            ));
        };
        let v = cuecue_registry::Version::new(old, "").map_err(|e| flag_err("replace", a, &e))?;
        cuecue_registry::check_replacement(repl)
            .map_err(|e| flag_err("replace", a, &format!("invalid replacement {repl:?}: {e}")))?;
        out.push((v.path().to_owned(), Some(repl.to_owned())));
    }
    for a in drop_replace {
        let v =
            cuecue_registry::Version::new(a, "").map_err(|e| flag_err("drop-replace", a, &e))?;
        out.push((v.path().to_owned(), None));
    }
    Ok(out)
}

/// Go's `runLocalEdits`: applies replace edits to `cue.mod/local-module.cue`, which lists
/// every dependency of the main-module view; `base` is the edited `module.cue`.
fn edit_local(root: &Path, base: &ModFile, edits: &[ReplaceEdit]) -> Result<()> {
    let path = root.join("cue.mod/local-module.cue");
    let mut local = match std::fs::read(&path) {
        Ok(data) => ModFile::parse_local(&data, &path.display().to_string(), base).map_err(err)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => base.clone(),
        Err(e) => return Err(err(e)),
    };
    for (mpath, repl) in edits {
        match repl {
            Some(r) => local
                .deps
                .entry(mpath.clone())
                .or_default()
                .replace_with
                .clone_from(r),
            None => {
                if let Some(d) = local.deps.get_mut(mpath) {
                    d.replace_with.clear();
                    // A replace-only placeholder means nothing without its replace.
                    if d.version.is_empty() {
                        local.deps.remove(mpath);
                    }
                }
            }
        }
    }
    if !local.has_replace() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(err(e)),
            _ => Ok(()),
        };
    }
    write_if_changed(&path, &local.format_local(base))
}
