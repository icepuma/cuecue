//! Runs the conformance corpus against cuecue with a ratchet on
//! `tests/conformance/baseline.txt` (case IDs, plus `ID msg` for exact diagnostics).
//! `CUECUE_BLESS=1` rewrites the baseline.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;

use cuecue_conformance::{corpus_dir, load_corpus, run_corpus};

#[test]
fn corpus() -> Result<(), String> {
    let dir = corpus_dir();
    let cases = load_corpus(&dir)?;
    assert!(!cases.is_empty(), "no cases under {}", dir.display());

    let report = run_corpus(&cases);
    println!("{}", report.table());
    if let Some(path) = std::env::var_os("CUECUE_FAILURES") {
        let mut text = String::new();
        for (id, why) in &report.failures {
            let _ = writeln!(text, "=== {id}\n{why}");
        }
        for (id, want, got) in &report.message_diffs {
            let _ = writeln!(text, "=== {id} msg\n--- want\n{want}\n--- got\n{got}");
        }
        fs::write(path, text).map_err(|e| format!("failures: {e}"))?;
    }

    if !report.failures.is_empty() || !report.message_diffs.is_empty() {
        return Err(format!(
            "conformance failures {:?}, diagnostic differences {:?}",
            report.failures, report.message_diffs
        ));
    }
    let baseline_path = dir.join("baseline.txt");
    let baseline: BTreeSet<String> = fs::read_to_string(&baseline_path)
        .map_err(|e| e.to_string())?
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect();

    let mut passing = report.passing;
    passing.extend(
        report
            .matching_messages
            .iter()
            .map(|id| format!("{id} msg")),
    );
    for id in passing.difference(&baseline) {
        println!("newly passing: {id}");
    }
    let regressed: Vec<_> = baseline.difference(&passing).collect();
    if regressed.is_empty() && std::env::var_os("CUECUE_BLESS").is_some_and(|v| v == "1") {
        let mut text = String::from("# Passing conformance cases. Rewrite with CUECUE_BLESS=1.\n");
        for id in &passing {
            text.push_str(id);
            text.push('\n');
        }
        return fs::write(&baseline_path, text).map_err(|e| format!("bless: {e}"));
    }
    for id in &regressed {
        println!("Missing baseline case {id}");
    }
    if regressed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} baseline cases regressed", regressed.len()))
    }
}
