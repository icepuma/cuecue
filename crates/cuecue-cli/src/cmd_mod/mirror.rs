//! `cue mod mirror` (Go's `runModMirror`): copies modules and their dependencies from one
//! registry to another.

use std::collections::HashSet;
use std::io::Write as _;

use cuecue_registry::{Env, MirrorWrites, ModFile, Registry, Resolver, Version, semver};

use super::{err, module_file, module_root};
use crate::{Fail, Result};

pub(super) struct Flags<'a> {
    pub dry_run: bool,
    pub no_deps: bool,
    pub from: &'a str,
    pub to: &'a str,
    pub all_versions: bool,
    pub use_mod: bool,
}

/// A registry configured from `--from`/`--to`, or `$CUE_REGISTRY` when that is empty.
fn registry(flag: &str) -> Result<Registry> {
    let s = if flag.is_empty() {
        std::env::var("CUE_REGISTRY").unwrap_or_default()
    } else {
        flag.to_owned()
    };
    Ok(Registry::new(
        Resolver::from_cue_registry(&s).map_err(err)?,
        Env::process(),
    ))
}

pub(super) fn mirror(args: &[String], f: &Flags<'_>) -> Result<()> {
    if args.is_empty() && !f.use_mod {
        return Err(Fail::new("nothing to do; provide arguments or --mod"));
    }
    let src = registry(f.from)?;
    let dst = registry(f.to)?;
    let mf = if f.use_mod {
        let path = module_file(&module_root()?);
        let data = std::fs::read(&path).map_err(err)?;
        Some(ModFile::parse_non_strict(&data, &path.display().to_string()).map_err(err)?)
    } else {
        None
    };
    let mut modules = args.to_vec();
    if let Some(mf) = mf.as_ref().filter(|_| modules.is_empty()) {
        modules = mf
            .dep_versions()
            .iter()
            .map(|v| {
                if f.all_versions {
                    v.base_path().to_owned()
                } else {
                    v.to_string()
                }
            })
            .collect();
    }
    let mut expanded = Vec::new();
    for m in &modules {
        let (mpath, mvers) = m.split_once('@').unwrap_or((m, ""));
        if !mvers.is_empty() && semver::canonical(mvers) == mvers {
            expanded.push(Version::parse(m).map_err(err)?);
            continue;
        }
        if let Some(mf) = &mf {
            expanded.push(mf.module_for_import(mpath).ok_or_else(|| {
                Fail::new(format!("no version for {mpath:?} found in module file"))
            })?);
            continue;
        }
        let versions = src.module_versions(m).map_err(err)?;
        if versions.is_empty() {
            return Err(Fail::new(format!("no versions found for module {m}")));
        }
        if f.all_versions {
            for v in &versions {
                expanded.push(Version::new(mpath, v).map_err(err)?);
            }
        } else {
            let latest = cuecue_registry::latest_version(&versions).unwrap_or_default();
            expanded.push(Version::new(mpath, latest).map_err(err)?);
        }
    }
    let mut mm = Mirror {
        src: &src,
        dst: &dst,
        no_deps: f.no_deps,
        dry_run: f.dry_run,
        done: HashSet::new(),
    };
    for mv in &expanded {
        mm.with_deps(mv)?;
    }
    Ok(())
}

struct Mirror<'a> {
    src: &'a Registry,
    dst: &'a Registry,
    no_deps: bool,
    dry_run: bool,
    done: HashSet<Version>,
}

impl Mirror<'_> {
    /// `mirrorWithDeps`: the dependencies first, depth first, then the module itself.
    fn with_deps(&mut self, mv: &Version) -> Result<()> {
        self.done.insert(mv.clone());
        let data = self.src.module_file(mv).map_err(err)?;
        let mf = ModFile::parse(&data, &format!("{mv}/cue.mod/module.cue")).map_err(err)?;
        if !self.no_deps {
            for dep in mf.dep_versions() {
                if !self.done.contains(&dep) {
                    self.with_deps(&dep)?;
                }
            }
        }
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "mirroring {mv}");
        let mut print = |line: String| {
            let _ = writeln!(out, "{line}");
        };
        let mut writes = if self.dry_run {
            MirrorWrites::DryRun(&mut print)
        } else {
            MirrorWrites::Push
        };
        self.src.mirror(self.dst, mv, &mut writes).map_err(err)
    }
}
