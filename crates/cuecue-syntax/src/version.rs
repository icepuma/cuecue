//! Language versions and per-file experiments, mirroring `cuelang.org/go/internal/cueexperiment`.

use std::cmp::Ordering;

/// The language version of the pinned `cue` (v0.18.0).
pub(crate) const LATEST: &str = "v0.18.0";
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

/// Compares two versions; invalid versions sort first.
#[allow(clippy::many_single_char_names)]
pub(crate) fn compare(a: &str, b: &str) -> Ordering {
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
pub(crate) fn check_language_version(v: &str) -> Result<(), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
