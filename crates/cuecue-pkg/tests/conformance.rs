//! Runs the upstream `pkg/**` txtar cases of the conformance corpus through `Runtime` with
//! every builtin package registered, and reports pass counts per package.
//!
//! `CUECUE_PKG_VERBOSE=1` prints each failure.

#[path = "common/eval.rs"]
mod common;

use std::collections::BTreeMap;

use std::collections::BTreeSet;

use cuecue_conformance::{Case, Expect, Outcome, compare, corpus_dir, load_corpus};

/// The `path: message` lines of an error report, without positions.
fn error_lines(s: &str) -> BTreeSet<String> {
    s.lines()
        .filter(|l| !l.starts_with(char::is_whitespace) && !l.is_empty())
        .map(|l| l.strip_suffix(':').unwrap_or(l).to_owned())
        .collect()
}

fn export(case: &Case) -> Result<Vec<serde_json::Value>, String> {
    let (_, src) = case
        .files
        .iter()
        .find(|(n, _)| n == "in.cue")
        .ok_or("no in.cue")?;
    let json = common::export(src)?;
    serde_json::from_str(&json)
        .map(|v| vec![v])
        .map_err(|e| format!("bad json {json}: {e}"))
}

#[test]
fn pkg_cases() {
    let cases = load_corpus(&corpus_dir()).expect("corpus loads");
    let verbose = std::env::var_os("CUECUE_PKG_VERBOSE").is_some();
    let mut by_pkg: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut passing = 0;
    for case in cases.iter().filter(|c| c.id.starts_with("pkg/")) {
        let pkg = case.id["pkg/".len()..]
            .rsplit_once('/')
            .map_or("", |(p, _)| p)
            .to_owned();
        let result = export(case);
        let agree = if let (Expect::Error(want), Err(got)) = (&case.expect, &result) {
            let want = error_lines(want);
            let got = error_lines(got);
            if verbose {
                for l in want.difference(&got) {
                    println!("MISSING {}: {l}", case.id);
                }
                for l in got.difference(&want) {
                    println!("EXTRA {}: {l}", case.id);
                }
            }
            want == got
        } else {
            true
        };
        let (outcome, _) = compare(case, result);
        let row = by_pkg.entry(pkg).or_default();
        row.0 += 1;
        match outcome {
            Outcome::Pass if agree => {
                row.1 += 1;
                passing += 1;
            }
            Outcome::Fail(why) if verbose => println!("FAIL {}: {why}\n", case.id),
            _ => {}
        }
    }
    println!("{:<18} {:>5} {:>5}", "package", "total", "pass");
    for (p, (t, ok)) in &by_pkg {
        println!("{p:<18} {t:>5} {ok:>5}");
    }
    println!("passing: {passing}");
    let total: usize = by_pkg.values().map(|(n, _)| n).sum();
    assert!(total >= 60, "only {total} package cases");
    assert_eq!(passing, total);
}

/// Exercise single-file evaluation. Set `CUECUE_PKG_FILE` to print an additional export.
#[test]
fn eval_file() {
    let source = "import \"math\"\nout: math.Sqrt(81)\n";
    assert_eq!(common::export(source).expect("single file"), r#"{"out":9}"#);
    if let Some(f) = std::env::var_os("CUECUE_PKG_FILE") {
        let src = std::fs::read_to_string(f).expect("readable file");
        match common::export(&src) {
            Ok(j) => println!("{j}"),
            Err(e) => println!("ERROR\n{e}"),
        }
    }
}
