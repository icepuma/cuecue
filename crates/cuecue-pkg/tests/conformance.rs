//! Runs the upstream `pkg/**` txtar cases of the conformance corpus through `Runtime` with
//! every builtin package registered, and reports pass counts per package.
//!
//! `CUECUE_PKG_VERBOSE=1` prints each failure.

#[path = "common/eval.rs"]
mod common;

use std::collections::BTreeMap;

use std::collections::BTreeSet;

use cuecue_conformance::{Case, Expect, Outcome, Runner, corpus_dir, load_corpus, run_case};

/// The `path: message` lines of an error report, without positions.
fn error_lines(s: &str) -> BTreeSet<String> {
    s.lines()
        .filter(|l| !l.starts_with(char::is_whitespace) && !l.is_empty())
        .map(|l| l.strip_suffix(':').unwrap_or(l).to_owned())
        .collect()
}

struct Pkg;

impl Runner for Pkg {
    fn export(&self, case: &Case) -> Result<Vec<serde_json::Value>, String> {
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
}

/// Cases known to pass exactly (exported JSON, or every error line);  the test fails if one of them regresses.
const MIN_PASSING: usize = 47;

#[test]
fn pkg_cases() {
    let cases = load_corpus(&corpus_dir()).expect("corpus loads");
    let verbose = std::env::var_os("CUECUE_PKG_VERBOSE").is_some();
    let mut by_pkg: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    let mut passing = 0;
    for case in cases.iter().filter(|c| c.id.starts_with("pkg/")) {
        let pkg = case.id["pkg/".len()..]
            .rsplit_once('/')
            .map_or("", |(p, _)| p)
            .to_owned();
        let (outcome, _) = run_case(Some(&Pkg), case);
        // An error case agrees when every `path: message` line is reproduced exactly.
        let agree = match &case.expect {
            Expect::Error(want) => Pkg
                .export(case)
                .err()
                .map(|got| error_lines(&got) == error_lines(want)),
            _ => None,
        };
        if verbose && agree == Some(false) {
            let want = error_lines(match &case.expect {
                Expect::Error(w) => w,
                _ => "",
            });
            let got = error_lines(&Pkg.export(case).err().unwrap_or_default());
            for l in want.difference(&got) {
                println!("MISSING {}: {l}", case.id);
            }
            for l in got.difference(&want) {
                println!("EXTRA   {}: {l}", case.id);
            }
        }
        let row = by_pkg.entry(pkg).or_default();
        row.0 += 1;
        match outcome {
            Outcome::Pass if agree != Some(false) => {
                row.1 += 1;
                passing += 1;
            }
            Outcome::Fail(why) if verbose => println!("FAIL {}: {why}\n", case.id),
            _ => {}
        }
    }
    println!("{:<18} {:>5} {:>5}", "package", "total", "pass");
    for (p, (t, ok, _)) in &by_pkg {
        println!("{p:<18} {t:>5} {ok:>5}");
    }
    println!("passing: {passing}");
    assert!(passing >= MIN_PASSING, "{passing} < {MIN_PASSING} passing");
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
