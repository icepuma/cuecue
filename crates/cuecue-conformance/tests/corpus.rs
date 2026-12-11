//! Runs the conformance corpus against cuecue with a ratchet on
//! `tests/conformance/baseline.txt` (ids of passing cases).
//! `CUECUE_BLESS=1` rewrites the baseline.

use std::collections::BTreeSet;
use std::fs;

use cuecue_conformance::{Runner, corpus_dir, load_corpus, run_corpus};

/// The implementation under test. None until the evaluator can export.
fn runner() -> Option<Box<dyn Runner>> {
    None
}

#[test]
fn corpus() -> Result<(), String> {
    let dir = corpus_dir();
    let cases = load_corpus(&dir)?;
    assert!(!cases.is_empty(), "no cases under {}", dir.display());

    let runner = runner();
    let report = run_corpus(runner.as_deref(), &cases);
    println!("{}", report.table());

    let baseline_path = dir.join("baseline.txt");
    let baseline: BTreeSet<String> = fs::read_to_string(&baseline_path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect();

    for id in report.passing.difference(&baseline) {
        println!("newly passing: {id}");
    }
    if runner.is_none() {
        return Ok(());
    }
    if std::env::var_os("CUECUE_BLESS").is_some_and(|v| v == "1") {
        let mut text = String::from("# Passing conformance cases. Rewrite with CUECUE_BLESS=1.\n");
        for id in &report.passing {
            text.push_str(id);
            text.push('\n');
        }
        return fs::write(&baseline_path, text).map_err(|e| format!("bless: {e}"));
    }
    let regressed: Vec<_> = baseline.difference(&report.passing).collect();
    for id in &regressed {
        let why = report
            .failures
            .iter()
            .find(|(f, _)| f == *id)
            .map_or("skipped or missing", |(_, w)| w.as_str());
        println!("REGRESSED {id}: {why}");
    }
    if regressed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} baseline cases regressed", regressed.len()))
    }
}
