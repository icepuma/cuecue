//! Two-file tidying (Go's `modload.tidy`): the published view of `cue.mod/module.cue`, and the
//! main-module view of `cue.mod/local-module.cue` with module replaces applied, kept in sync.

use super::{Loader, all_module_imports, read_module_file};
use crate::cache::ModuleCache;
use crate::error::{Error, Result};
use crate::modfile::{Dep, ModFile};
use crate::module::Version;
use crate::mvs::Requirements;
use crate::replace::{MainModule, Target, replace_target};
use crate::semver;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The files `cue mod tidy` writes.
#[derive(Clone, Debug, Default)]
pub struct Tidied {
    /// The tidied `cue.mod/module.cue`; `None` with `local_only`.
    pub module: Option<ModFile>,
    /// The tidied `cue.mod/local-module.cue`, or `None` if the file should not exist because no
    /// module replaces remain.
    pub local: Option<ModFile>,
}

/// Resolves all imports of the module rooted at `module_root`, adding missing dependencies at
/// their latest version and dropping unused ones. With module replaces (in
/// `cue.mod/local-module.cue`, or migrated from `module.cue`) the main-module view is tidied
/// too; `local_only` tidies only that view.
pub fn tidy(cache: &ModuleCache, module_root: &Path, local_only: bool) -> Result<Tidied> {
    run(cache, module_root, local_only, false)
}

/// Fails with [`Error::NotTidy`] if [`tidy`] would change the module's files.
pub fn check_tidy(cache: &ModuleCache, module_root: &Path, local_only: bool) -> Result<()> {
    run(cache, module_root, local_only, true).map(|_| ())
}

const LOCAL_ONLY_HINT: &str =
    "\n\t(if a replaced module is not available in a registry, use 'cue mod tidy --local-only')";

fn run(cache: &ModuleCache, root: &Path, local_only: bool, check: bool) -> Result<Tidied> {
    let base = read_module_file(root)?;
    let main = Version::new(&base.qualified_module(), "")
        .map_err(|e| Error::Resolve(format!("cue.mod/module.cue: invalid module path: {e}")))?;
    let (local_mf, local_exists) = read_local_module_file(root, &base)?;
    let local_mf = merge_local_replaces(&base, local_mf.as_ref())?;
    let mut imports = BTreeSet::new();
    all_module_imports(root, root, true, &mut imports)?;
    let roots: Vec<String> = imports.into_iter().collect();
    let loader = |repl| Loader {
        cache,
        main: main.clone(),
        main_dir: root.to_owned(),
        repl,
    };

    // The published view first: its selected versions seed the replacement targets.
    let mut rs_pub = None;
    if !local_only {
        let orig = Requirements::new(
            main.clone(),
            base.dep_versions(),
            base.default_major_versions(),
        );
        let rs = match loader(None).tidy_once(&roots, orig.clone(), check) {
            Ok(rs) => rs,
            Err(e) if local_mf.is_some() => {
                return Err(match e {
                    Error::NotTidy { reason } => Error::NotTidy {
                        reason: Some(reason.unwrap_or_default() + LOCAL_ONLY_HINT),
                    },
                    e => Error::Resolve(format!(
                        "cannot resolve published module.cue: {e}{LOCAL_ONLY_HINT}"
                    )),
                });
            }
            Err(e) => return Err(e),
        };
        if check && !equal_requirements(&orig, &rs) {
            return Err(Error::NotTidy { reason: None });
        }
        rs_pub = Some(rs);
    }

    // The main-module view, with replaces applied.
    let mut rs_local = None;
    if let Some(lmf) = &local_mf {
        let seeded = seed_replacement_targets(cache, lmf, rs_pub.as_ref())?;
        let orig = Requirements::new(
            main.clone(),
            seeded.dep_versions(),
            seeded.default_major_versions(),
        );
        let mm = MainModule::with_file(root, base.clone(), seeded)?;
        let rs = loader(Some(mm)).tidy_once(&roots, orig, check)?;
        if check {
            // Against the file as written, without the seeded targets.
            let on_disk = Requirements::new(
                main.clone(),
                lmf.dep_versions(),
                lmf.default_major_versions(),
            );
            if !equal_requirements(&on_disk, &rs) {
                return Err(Error::NotTidy { reason: None });
            }
        }
        rs_local = Some(rs);
    }

    let (max_vers, defaults) = merge_requirements(rs_pub.as_ref(), rs_local.as_ref());
    if check {
        let not_tidy = |r: &str| {
            Err(Error::NotTidy {
                reason: Some(r.to_owned()),
            })
        };
        if base.has_replace() {
            return not_tidy(
                "cue.mod/module.cue has a module replace that should be moved to cue.mod/local-module.cue",
            );
        }
        if local_exists && local_mf.is_none() {
            return not_tidy(
                "cue.mod/local-module.cue has no module replaces and should be removed",
            );
        }
        // module.cue must advertise the maximum version of every dependency across both views.
        if let (Some(rs), Some(_)) = (&rs_pub, &rs_local)
            && from_requirements(&base, rs, &max_vers, &defaults, None).deps != base.deps
        {
            return Err(Error::NotTidy { reason: None });
        }
        return Ok(Tidied::default());
    }
    Ok(Tidied {
        module: rs_pub.map(|rs| from_requirements(&base, &rs, &max_vers, &defaults, None)),
        local: rs_local
            .map(|rs| from_requirements(&base, &rs, &max_vers, &defaults, local_mf.as_ref()))
            .filter(ModFile::has_replace),
    })
}

/// `equalRequirements`.
fn equal_requirements(a: &Requirements, b: &Requirements) -> bool {
    let b_roots: Vec<&Version> = b.roots().iter().filter(|v| v.path() != "local").collect();
    a.roots().iter().eq(b_roots) && a.default_major_versions() == b.default_major_versions()
}

/// `readLocalModuleFile`: the optional `cue.mod/local-module.cue`, and whether it exists.
fn read_local_module_file(root: &Path, base: &ModFile) -> Result<(Option<ModFile>, bool)> {
    match std::fs::read(root.join("cue.mod/local-module.cue")) {
        Ok(data) => Ok((
            Some(ModFile::parse_local(
                &data,
                "cue.mod/local-module.cue",
                base,
            )?),
            true,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((None, false)),
        Err(e) => Err(Error::Resolve(format!(
            "cannot read cue.mod/local-module.cue: {e}"
        ))),
    }
}

/// `mergeLocalReplaces`: the main-module view, folding `replaceWith` fields of `module.cue` into
/// the local file's (which wins); `None` if neither replaces anything.
fn merge_local_replaces(base: &ModFile, local: Option<&ModFile>) -> Result<Option<ModFile>> {
    let mut deps = local.map_or_default(|l| l.deps.clone());
    for (mpath, bdep) in base.deps.iter().filter(|(_, d)| !d.replace_with.is_empty()) {
        match deps.get_mut(mpath) {
            Some(d) => {
                if d.replace_with.is_empty() {
                    d.replace_with.clone_from(&bdep.replace_with);
                }
                if d.version.is_empty() {
                    d.version.clone_from(&bdep.version);
                }
            }
            None => {
                deps.insert(mpath.clone(), bdep.clone());
            }
        }
    }
    let eff = ModFile {
        deps,
        ..base.clone()
    };
    if !eff.has_replace() {
        return Ok(None);
    }
    eff.init(false).map_err(|reason| Error::ModFile {
        file: String::new(),
        reason,
    })?;
    Ok(Some(eff))
}

/// `seedReplacementTargets`: every module-version replacement target listed as an ordinary
/// dependency with a version, so it takes part in version selection.
fn seed_replacement_targets(
    cache: &ModuleCache,
    local: &ModFile,
    rs_pub: Option<&Requirements>,
) -> Result<ModFile> {
    let mut deps = local.deps.clone();
    for (mpath, dep) in local
        .deps
        .iter()
        .filter(|(_, d)| !d.replace_with.is_empty())
    {
        let (base, vers) = match replace_target(&dep.replace_with)
            .map_err(|e| Error::Resolve(format!("invalid replace value for {mpath}: {e}")))?
        {
            Target::Dir => continue,
            Target::Module { base, version } => (base, version),
        };
        let mut major = semver::major(&vers).to_owned();
        if major.is_empty() {
            major = default_major_for_base(local, rs_pub, &base).map_err(|e| {
                Error::Resolve(format!(
                    "cannot resolve major version for replacement target {base:?}: {e}"
                ))
            })?;
        }
        let target = format!("{base}@{major}");
        if deps.get(&target).is_some_and(|d| !d.version.is_empty()) {
            continue;
        }
        // A full version in the replace directive is a floor for the target.
        let floor = if semver::canonical(&vers) == vers {
            vers
        } else {
            String::new()
        };
        let version = seed_version(cache, &target, floor, rs_pub).map_err(|e| {
            Error::Resolve(format!(
                "cannot determine version for replacement target {target:?}: {e}"
            ))
        })?;
        deps.insert(
            target,
            Dep {
                version,
                ..Dep::default()
            },
        );
    }
    let seeded = ModFile {
        deps,
        ..local.clone()
    };
    seeded.init(false).map_err(|reason| Error::ModFile {
        file: String::new(),
        reason,
    })?;
    Ok(seeded)
}

/// `seedVersion`: the higher of the published view's selection and `floor`, else the latest
/// version in the registry.
fn seed_version(
    cache: &ModuleCache,
    target: &str,
    floor: String,
    rs_pub: Option<&Requirements>,
) -> Result<String> {
    let mut best = floor;
    if let Some(v) = rs_pub
        .and_then(|rs| rs.root_selected(target))
        .filter(|v| !v.is_empty() && *v != "none")
        && (best.is_empty() || semver::compare(v, &best).is_gt())
    {
        v.clone_into(&mut best);
    }
    if !best.is_empty() {
        return Ok(best);
    }
    cache
        .module_versions(target)?
        .pop()
        .ok_or_else(|| Error::Resolve("no versions found in registry".into()))
}

/// `defaultMajorForBase`: the major version of a bare-path replacement target.
fn default_major_for_base(
    local: &ModFile,
    rs_pub: Option<&Requirements>,
    base: &str,
) -> std::result::Result<String, &'static str> {
    if let Some(m) = local
        .default_major_versions()
        .remove(base)
        .filter(|m| !m.is_empty())
    {
        return Ok(m);
    }
    let rs = rs_pub.ok_or("no published view available to resolve a default major version")?;
    let mut found = "";
    for v in rs.roots().iter().filter(|v| v.base_path() == base) {
        let m = semver::major(v.version());
        if !found.is_empty() && found != m {
            return Err("multiple major versions present");
        }
        found = m;
    }
    if found.is_empty() {
        return Err("not a published dependency");
    }
    Ok(found.to_owned())
}

/// `mergeRequirements`: the maximum version of every module path in either view, and the
/// union of their default major versions (the local view winning).
fn merge_requirements(
    a: Option<&Requirements>,
    b: Option<&Requirements>,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut max_vers: BTreeMap<String, String> = BTreeMap::new();
    let mut defaults = BTreeMap::new();
    for rs in [a, b].into_iter().flatten() {
        for v in rs.roots().iter().filter(|v| v.path() != "local") {
            let cur = max_vers.entry(v.path().to_owned()).or_default();
            if cur.is_empty() || semver::compare(v.version(), cur).is_gt() {
                v.version().clone_into(cur);
            }
        }
        defaults.extend(
            rs.default_major_versions()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone())),
        );
    }
    (max_vers, defaults)
}

/// `modfileFromRequirements`: a module file with `old`'s identity and `rs`'s roots, each at the
/// higher of its own and `max_vers`'s version; `repl_source` re-attaches its `replaceWith`
/// fields (for `local-module.cue`).
pub(super) fn from_requirements(
    old: &ModFile,
    rs: &Requirements,
    max_vers: &BTreeMap<String, String>,
    defaults: &BTreeMap<String, String>,
    repl_source: Option<&ModFile>,
) -> ModFile {
    let repl_by_path = repl_source.map_or_default(replace_by_path);
    let deps = rs
        .roots()
        .iter()
        .filter(|v| v.path() != "local")
        .map(|v| {
            let mut version = v.version().to_owned();
            if let Some(mv) = max_vers.get(v.path())
                && semver::compare(mv, &version).is_gt()
            {
                version.clone_from(mv);
            }
            let dep = Dep {
                default: defaults.get(v.base_path()).map_or("", String::as_str)
                    == semver::major(&version),
                replace_with: repl_by_path.get(v.path()).cloned().unwrap_or_default(),
                version,
            };
            (v.path().to_owned(), dep)
        })
        .collect();
    ModFile {
        deps,
        ..old.clone()
    }
}

/// `replaceByPath`: the normalized `replaceWith` of each dependency, by module path.
fn replace_by_path(mf: &ModFile) -> BTreeMap<String, String> {
    mf.deps
        .iter()
        .filter(|(_, d)| !d.replace_with.is_empty())
        .map(|(mpath, d)| {
            let repl = normalize_replace(&d.replace_with).unwrap_or_else(|| d.replace_with.clone());
            let key = Version::new(mpath, &d.version)
                .map_or_else(|_| mpath.clone(), |mv| mv.path().to_owned());
            (key, repl)
        })
        .collect()
}

/// `normalizeReplace`: a module-version target naming a full version reduced to its major
/// version; anything else unchanged.
fn normalize_replace(s: &str) -> Option<String> {
    match replace_target(s).ok()? {
        Target::Dir => Some(s.to_owned()),
        Target::Module { base, version } if !version.is_empty() => {
            Some(format!("{base}@{}", semver::major(&version)))
        }
        Target::Module { base, .. } => Some(base),
    }
}
