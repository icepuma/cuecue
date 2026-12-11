//! `cue mod upgrade` (Go's `runModUpgrade`): rewrites the module's files for a newer language
//! version, then records that version in `cue.mod/module.cue`.

use cuecue_registry::{LANGUAGE_VERSION, ModFile, semver};
use cuecue_syntax::version;
use cuecue_tools::fix::Options;

use crate::cmd_fix::{
    Rewritten, find_module_root, io_why, report_rewrites, rewrite_module, write_file_atomic,
    write_rewrites,
};
use crate::{Fail, Result};

pub(super) fn upgrade(target: &str, force: bool) -> Result<()> {
    if !semver::is_valid(target) {
        return Err(Fail::new(format!(
            "invalid version {target:?}; must be valid semantic version (see http://semver.org)"
        )));
    }
    if semver::compare(target, LANGUAGE_VERSION).is_gt() {
        return Err(Fail::new(format!(
            "language version {target} is too new for this cue, which supports up to {LANGUAGE_VERSION}"
        )));
    }
    let root = find_module_root()?;
    // Go's `parseModuleFile`.
    let path = root.join("cue.mod").join("module.cue");
    let old = std::fs::read(&path).map_err(|e| Fail::new(e.to_string()))?;
    let mut mf = ModFile::parse(&old, &path.to_string_lossy()).map_err(super::suggest)?;
    let Some(current) = mf.language.clone().filter(|v| !v.is_empty()) else {
        return Err(Fail::new(
            "no language version declared in module.cue; run 'cue mod fix'",
        ));
    };
    match semver::compare(target, &current) {
        std::cmp::Ordering::Equal => {
            eprintln!("module is already at {current}");
            return Ok(());
        }
        std::cmp::Ordering::Less => {
            return Err(Fail::new(format!(
                "version {target} is older than the module's {current}"
            )));
        }
        std::cmp::Ordering::Greater => {}
    }

    let opts = Options {
        upgrade_version: Some(target.to_owned()),
        ..Options::default()
    };
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let (mut results, run_err) = rewrite_module(&root, &current, target, &opts)?;
    let (skipped, failed) = report_rewrites(&results);
    if let Some(e) = run_err {
        return Err(Fail::new(e));
    }

    if failed > 0 && !force {
        eprintln!(
            "mod upgrade: {failed} file(s) could not be converted; nothing written, language version left at {current}"
        );
        let exps = upgrade_fixes(&current, target);
        if exps.is_empty() {
            eprintln!("    fix the files above by hand, then run the upgrade again");
        } else if exps
            .iter()
            .all(|e| version::can_apply_fix(e, &current, &current).is_ok())
        {
            eprintln!(
                "    to convert the other files now and stay at {current}, then fix the files above by hand and run the upgrade again:"
            );
            eprintln!("        cue fix -f --exp={}", exps.join(","));
        } else {
            eprintln!(
                "    {current} cannot carry @experiment attributes for {}: fix the files above by hand, then run the upgrade again",
                exps.join(",")
            );
        }
        eprintln!("    to upgrade anyway, leaving those files invalid at {target}:");
        eprintln!("        cue mod upgrade --force {target}");
        return Err(Fail::new(""));
    }

    let n = write_rewrites(&mut results);
    if n > 0 {
        eprintln!(
            "mod upgrade: {n} file(s) could not be written; language version left at {current}"
        );
        review_notice(&results);
        return Err(Fail::new(""));
    }
    mf.language = Some(target.to_owned());
    let data = mf.format();
    // Go's `writeUpgradedModuleFile`.
    if old != data.as_bytes()
        && let Err(e) = write_file_atomic(&path, &data)
    {
        eprintln!("cue.mod/module.cue: write: {}", io_why(&e));
        eprintln!(
            "mod upgrade: 1 file(s) could not be written; language version left at {current}"
        );
        review_notice(&results);
        return Err(Fail::new(""));
    }

    match (failed, skipped) {
        (0, 0) => {}
        (0, s) => eprintln!("mod upgrade: language version set to {target}; {s} file(s) skipped"),
        (f, 0) => eprintln!(
            "mod upgrade: {f} file(s) could not be converted; language version set to {target} (--force)"
        ),
        (f, s) => eprintln!(
            "mod upgrade: {f} file(s) could not be converted, {s} skipped; language version set to {target} (--force)"
        ),
    }
    review_notice(&results);
    if failed > 0 {
        return Err(Fail::new(""));
    }
    Ok(())
}

/// Go's `upgradeFixes`: the experiments between the versions that `cue fix --exp` can apply.
fn upgrade_fixes(version: &str, target: &str) -> Vec<String> {
    version::upgradable(version, target)
        .into_iter()
        .filter(|e| e == "explicitopen" || e == "aliasv2")
        .collect()
}

/// Names the written files whose rewrite added `TODO(cue-fix)` comments (Go's `markedFiles`).
fn review_notice(results: &[Rewritten]) {
    let marked: Vec<&str> = results
        .iter()
        .filter(|r| r.marked && r.written)
        .map(|r| r.rel.as_str())
        .collect();
    if !marked.is_empty() {
        eprintln!(
            "mod upgrade: review the TODO(cue-fix) comments the rewrite added in: {}",
            marked.join(", ")
        );
    }
}
