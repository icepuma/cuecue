//! Language versions and per-file experiments, mirroring `cuelang.org/go/internal/cueexperiment`.
//!
//! The parser reads a file's experiments; the public functions here are the lifecycle queries
//! that tools rewriting files for an experiment (`cue fix --exp`) make.

use std::cmp::Ordering;

/// The language version of the pinned `cue` (v0.18.0).
pub const LATEST: &str = "v0.18.0";
const EARLIEST: &str = "v0.8.0-alpha.0";

/// Parsed `vMAJOR.MINOR.PATCH[-pre]`.
fn parse(v: &str) -> Option<([u64; 3], &str)> {
    let rest = v.strip_prefix('v')?;
    let (core, pre) = rest.split_once('-').unwrap_or((rest, ""));
    let mut nums = [0u64; 3];
    let mut parts = core.split('.');
    for n in &mut nums {
        let p = parts.next()?;
        if p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || (p.len() > 1 && p.starts_with('0'))
        {
            return None;
        }
        *n = p.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((nums, pre))
}

/// Whether `v` is a canonical semantic version (`vX.Y.Z` with an optional pre-release).
fn is_canonical(v: &str) -> bool {
    match parse(v) {
        Some((_, pre)) => {
            !v.contains('+')
                && (pre.is_empty()
                    || pre.split('.').all(|id| {
                        !id.is_empty()
                            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                            && !(id.len() > 1
                                && id.starts_with('0')
                                && id.bytes().all(|b| b.is_ascii_digit()))
                    }))
        }
        None => false,
    }
}

/// Compares two versions like Go's `semver.Compare`; invalid versions sort first.
#[allow(clippy::many_single_char_names)]
pub fn compare(a: &str, b: &str) -> Ordering {
    match (parse(a), parse(b)) {
        (None, None) => Ordering::Equal,
        (None, _) => Ordering::Less,
        (_, None) => Ordering::Greater,
        (Some((na, pa)), Some((nb, pb))) => na.cmp(&nb).then_with(|| match (pa, pb) {
            ("", "") => Ordering::Equal,
            ("", _) => Ordering::Greater,
            (_, "") => Ordering::Less,
            _ => {
                let mut ia = pa.split('.');
                let mut ib = pb.split('.');
                loop {
                    match (ia.next(), ib.next()) {
                        (None, None) => return Ordering::Equal,
                        (None, _) => return Ordering::Less,
                        (_, None) => return Ordering::Greater,
                        (Some(x), Some(y)) => {
                            let o = match (x.parse::<u64>(), y.parse::<u64>()) {
                                (Ok(x), Ok(y)) => x.cmp(&y),
                                (Ok(_), Err(_)) => Ordering::Less,
                                (Err(_), Ok(_)) => Ordering::Greater,
                                _ => x.cmp(y),
                            };
                            if o != Ordering::Equal {
                                return o;
                            }
                        }
                    }
                }
            }
        }),
    }
}

/// Validates a language version, like Go's `cueversion.CheckLanguageVersion`.
pub fn check_language_version(v: &str) -> Result<(), String> {
    if !is_canonical(v) {
        return Err(format!(
            "language version {v:?} is not canonical (must include major, minor and patch versions)"
        ));
    }
    if compare(v, EARLIEST) == Ordering::Less {
        return Err(format!(
            "language version {v:?} is too early for module.cue schema (earliest allowed is {EARLIEST})"
        ));
    }
    if compare(v, LATEST) == Ordering::Greater {
        return Err(format!(
            "language version {v:?} may not be after current language version {LATEST}"
        ));
    }
    Ok(())
}

/// Experiments that affect parsing.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Experiments {
    pub(crate) struct_cmp: bool,
    pub(crate) explicit_open: bool,
    pub(crate) alias_v2: bool,
    pub(crate) try_: bool,
    pub(crate) functions: bool,
    pub(crate) open_lists: bool,
}

/// (name, preview, stable) for every per-file experiment of cue v0.18.0.
const TABLE: &[(&str, &str, Option<&str>)] = &[
    ("testing", "v0.13.0", None),
    ("accepted_", "v0.13.0", Some("v0.15.0")),
    ("structcmp", "v0.14.0", Some("v0.15.0")),
    ("explicitopen", "v0.15.0", Some("v0.18.0")),
    ("aliasv2", "v0.15.0", Some("v0.18.0")),
    ("try", "v0.16.0", None),
    ("shortcircuit", "v0.17.0", None),
    ("functions", "v0.18.0", None),
    ("openlists", "v0.18.0", None),
];

impl Experiments {
    /// Like Go's `cueexperiment.NewFile`: `version` empty means [`LATEST`]; `lists` are the
    /// bodies of `@experiment(...)` attributes.
    pub(crate) fn new(version: &str, lists: &[&str]) -> Result<Self, String> {
        let version = if version.is_empty() { LATEST } else { version };
        // Go skips empty attribute bodies, but not empty elements.
        let names: Vec<&str> = lists
            .iter()
            .filter(|l| !l.is_empty())
            .flat_map(|l| l.split(','))
            .map(str::trim)
            .collect();
        let mut errs = Vec::new();
        let mut on = [false; 9];
        for (i, &(name, preview, stable)) in TABLE.iter().enumerate() {
            if names.contains(&name) {
                if compare(version, preview) == Ordering::Less {
                    errs.push(format!(
                        "cannot set experiment {name:?} before version {preview}"
                    ));
                } else {
                    on[i] = true;
                }
            }
            if let Some(s) = stable
                && compare(version, s) != Ordering::Less
            {
                on[i] = true;
            }
        }
        let mut unknown: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| !TABLE.iter().any(|t| t.0 == *n))
            .collect();
        unknown.sort_unstable();
        unknown.dedup();
        for n in unknown {
            errs.push(format!("unknown experiment {n:?}"));
        }
        if !errs.is_empty() {
            return Err(errs.join("\n"));
        }
        Ok(Self {
            struct_cmp: on[2],
            explicit_open: on[3],
            alias_v2: on[4],
            try_: on[5],
            functions: on[7],
            open_lists: on[8],
        })
    }
}

/// The lifecycle of an experiment: `(preview, stable)`, if it is one of cue v0.18.0.
fn info(name: &str) -> Option<(&'static str, Option<&'static str>)> {
    // Go matches the experiment's field name case-insensitively.
    TABLE
        .iter()
        .find(|t| t.0.eq_ignore_ascii_case(name))
        .map(|t| (t.1, t.2))
}

fn is_stable_at(stable: Option<&str>, version: &str) -> bool {
    stable.is_some_and(|s| version.is_empty() || compare(version, s) != Ordering::Less)
}

/// Whether `experiment` is stable at `version` (Go's `cueexperiment.IsStable`); an empty
/// version is the latest.
pub fn is_stable(experiment: &str, version: &str) -> bool {
    info(experiment).is_some_and(|(_, s)| is_stable_at(s, version))
}

/// Whether a fix for `experiment` can move a file at `version` to `target` (Go's
/// `cueexperiment.CanApplyFix`).
///
/// # Errors
/// The reason it cannot, as Go words it.
pub fn can_apply_fix(experiment: &str, version: &str, target: &str) -> Result<(), String> {
    let Some((preview, stable)) = info(experiment) else {
        return Err(format!("unknown experiment {experiment:?}"));
    };
    // Go's isValidForVersion; no experiment of v0.18.0 is withdrawn.
    let valid = target.is_empty() || compare(target, preview) != Ordering::Less;
    if !valid && !version.is_empty() {
        return Err(format!(
            "experiment {experiment:?} requires language version {preview} or later, have {version}"
        ));
    }
    if is_stable_at(stable, version) {
        return Err(format!(
            "experiment {experiment:?} is already stable as of language version {}; files at this version use it without an attribute",
            stable.unwrap_or_default()
        ));
    }
    Ok(())
}

/// The experiments `--exp=all` names for a file at `orig` moved to `target`, sorted (Go's
/// `cueexperiment.GetActive`).
pub fn active(orig: &str, target: &str) -> Vec<String> {
    let mut v: Vec<String> = TABLE
        .iter()
        .filter(|&&(_, preview, stable)| {
            let too_early = !target.is_empty() && compare(target, preview) == Ordering::Less;
            let stable_already =
                stable.is_some_and(|s| target.is_empty() || compare(orig, s) != Ordering::Less);
            !too_early && !stable_already
        })
        .map(|t| t.0.to_owned())
        .collect();
    v.sort();
    v
}

/// The experiments that become stable when a file moves from `orig` to `target`, sorted
/// (Go's `cueexperiment.GetUpgradable`).
pub fn upgradable(orig: &str, target: &str) -> Vec<String> {
    let mut v: Vec<String> = TABLE
        .iter()
        .filter(|&&(_, preview, stable)| {
            stable.is_some_and(|s| {
                compare(target, preview) != Ordering::Less && compare(orig, s) == Ordering::Less
            })
        })
        .map(|t| t.0.to_owned())
        .collect();
    v.sort();
    v
}

/// The experiments that apply to a file (Go's `cueexperiment.File`): its language version,
/// the experiments it names, and which are on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct FileExperiments {
    version: String,
    names: Vec<String>,
    pub explicit_open: bool,
    pub alias_v2: bool,
    pub open_lists: bool,
    pub try_: bool,
    pub functions: bool,
    pub struct_cmp: bool,
}

impl FileExperiments {
    /// Go's `cueexperiment.NewFile`: the experiments of a file at `version` (empty for the
    /// latest) naming `lists`, each a comma-separated list.
    ///
    /// # Errors
    /// Unknown experiments and experiments set before their preview version.
    pub fn new(version: &str, lists: &[&str]) -> Result<Self, String> {
        let e = Experiments::new(version, lists)?;
        let mut names: Vec<String> = lists
            .iter()
            .filter(|l| !l.is_empty())
            .flat_map(|l| l.split(','))
            .map(|n| n.trim().to_owned())
            .collect();
        names.sort();
        names.dedup();
        Ok(Self {
            version: version.to_owned(),
            names,
            explicit_open: e.explicit_open,
            alias_v2: e.alias_v2,
            open_lists: e.open_lists,
            try_: e.try_,
            functions: e.functions,
            struct_cmp: e.struct_cmp,
        })
    }

    /// The language version the file is written for (empty if unknown).
    pub fn language_version(&self) -> &str {
        &self.version
    }

    /// The experiments the file names, sorted.
    pub fn experiments(&self) -> &[String] {
        &self.names
    }
}

/// The `CUE_EXPERIMENT` experiments of cue v0.18.0 (Go's `cueexperiment.Config`): name and
/// lifecycle tag.
const GLOBAL: &[(&str, &str)] = &[
    ("formatv2", "preview:v0.18.0,default:v0.18.0"),
    ("openapiv2", "preview:v0.18.0"),
    ("yamlgoccy", "preview:v0.18.0"),
    ("modules", "preview:v0.8.0,default:v0.9.0,stable:v0.11.0"),
    (
        "yamlv3decoder",
        "preview:v0.9.0,default:v0.9.0,stable:v0.11.0",
    ),
    (
        "decodeint64",
        "preview:v0.11.0,default:v0.12.0,stable:v0.13.0",
    ),
    ("embed", "preview:v0.10.0,default:v0.12.0,stable:v0.14.0"),
    ("toposort", "preview:v0.11.0,default:v0.12.0,stable:v0.14.0"),
    ("evalv3", "preview:v0.9.0,default:v0.13.0,stable:v0.15.0"),
    (
        "keepvalidators",
        "preview:v0.14.0,default:v0.14.0,stable:v0.15.0",
    ),
    (
        "cmdreferencepkg",
        "preview:v0.13.0,default:v0.14.0,stable:v0.16.0",
    ),
];

/// The global experiments a `CUE_EXPERIMENT` value turns on (Go's `cueexperiment.Init`):
/// the names of the enabled ones, or the error `cue` reports
/// (`error in CUE_EXPERIMENT: ...`, several joined by newlines).
pub fn global_experiments(env: &str) -> Result<Vec<&'static str>, String> {
    let wrap = |e: String| format!("error in CUE_EXPERIMENT: {e}");
    // parseEnvExperiments
    let mut set: Vec<(String, bool)> = Vec::new();
    for elem in env.split(',').filter(|e| !e.is_empty()) {
        let (name, val) = elem.split_once('=').unwrap_or((elem, ""));
        let on = match val {
            "" | "1" | "t" | "T" | "TRUE" | "true" | "True" => true,
            "0" | "f" | "F" | "FALSE" | "false" | "False" => false,
            _ => {
                return Err(wrap(format!(
                    "invalid value {val:?} for experiment {name:?}"
                )));
            }
        };
        match set.iter_mut().find(|(n, _)| n == name) {
            Some(e) => e.1 = on,
            None => set.push((name.to_owned(), on)),
        }
    }
    // parseConfig at the current language version.
    let mut errs = Vec::new();
    let mut out = Vec::new();
    for &(name, tag) in GLOBAL {
        let given = set
            .iter()
            .position(|(n, _)| n == name)
            .map(|i| set.remove(i).1);
        let (enabled, disabled) = (given == Some(true), given == Some(false));
        let mut on = false;
        for f in tag.split(',') {
            let (key, v) = f.split_once(':').unwrap_or((f, ""));
            let reached = compare(LATEST, v) != Ordering::Less;
            match key {
                "preview" if enabled => {
                    if reached {
                        on = true;
                    } else {
                        errs.push(format!("cannot set experiment {name:?} before version {v}"));
                    }
                }
                "default" if reached && !disabled => on = true,
                "stable" => {
                    on |= reached;
                    if disabled {
                        errs.push(format!("cannot disable stable experiment {name:?}"));
                    }
                }
                "withdrawn" if reached && enabled => {
                    errs.push(format!("cannot set rejected experiment {name:?}"));
                }
                _ => {}
            }
        }
        if on {
            out.push(name);
        }
    }
    let mut unknown: Vec<_> = set.into_iter().map(|(n, _)| n).collect();
    unknown.sort();
    errs.extend(unknown.iter().map(|n| format!("unknown experiment {n:?}")));
    if errs.is_empty() {
        Ok(out)
    } else {
        Err(wrap(errs.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global() {
        assert!(global_experiments("").is_ok_and(|e| e.contains(&"formatv2")));
        assert!(global_experiments("formatv2=0").is_ok_and(|e| !e.contains(&"formatv2")));
        assert!(global_experiments("openapiv2").is_ok_and(|e| e.contains(&"openapiv2")));
        assert_eq!(
            global_experiments("cmdreferencepkg=0"),
            Err(
                "error in CUE_EXPERIMENT: cannot disable stable experiment \"cmdreferencepkg\""
                    .into()
            )
        );
        assert_eq!(
            global_experiments("zz,bar=x"),
            Err("error in CUE_EXPERIMENT: invalid value \"x\" for experiment \"bar\"".into())
        );
        assert_eq!(
            global_experiments("zz,aa"),
            Err(
                "error in CUE_EXPERIMENT: unknown experiment \"aa\"\nunknown experiment \"zz\""
                    .into()
            )
        );
    }

    #[test]
    fn versions() {
        assert_eq!(compare("v0.17.0", "v0.18.0"), Ordering::Less);
        assert_eq!(compare("v0.8.0-alpha.0", "v0.8.0"), Ordering::Less);
        assert_eq!(compare("v0.10.0", "v0.9.0"), Ordering::Greater);
        assert!(check_language_version("v0.17.0").is_ok());
        assert!(check_language_version("v0.17").is_err());
        assert!(check_language_version("v0.19.0").is_err());
        assert!(check_language_version("v0.7.0").is_err());
    }

    #[test]
    fn experiments() {
        let e = Experiments::new("", &[]).unwrap_or_default();
        assert!(e.alias_v2 && e.explicit_open && e.struct_cmp && !e.try_);
        let e = Experiments::new("v0.17.0", &[]).unwrap_or_default();
        assert!(!e.alias_v2 && e.struct_cmp);
        assert!(Experiments::new("", &["try, functions"]).is_ok_and(|e| e.try_ && e.functions));
        assert!(Experiments::new("v0.17.0", &["functions"]).is_err());
        assert!(Experiments::new("", &["nope"]).is_err());
    }

    #[test]
    fn lifecycle() {
        assert!(is_stable("aliasv2", "v0.18.0") && !is_stable("aliasv2", "v0.17.0"));
        assert_eq!(
            can_apply_fix("explicitopen", "v0.13.0", "v0.13.0"),
            Err("experiment \"explicitopen\" requires language version v0.15.0 or later, have v0.13.0".into())
        );
        assert!(can_apply_fix("explicitopen", "v0.17.0", "v0.17.0").is_ok());
        assert_eq!(
            active("v0.17.0", "v0.17.0"),
            ["aliasv2", "explicitopen", "shortcircuit", "testing", "try"]
        );
        assert_eq!(
            active("v0.18.0", "v0.18.0"),
            ["functions", "openlists", "shortcircuit", "testing", "try"]
        );
        assert_eq!(
            upgradable("v0.17.0", "v0.18.0"),
            ["aliasv2", "explicitopen"]
        );
    }
}
