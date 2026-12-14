//! Differential conformance corpus: cases under `tests/conformance/cases`,
//! expectations written only by `scripts/oracle.sh` from the pinned `cue`.
//!
//! A case is a txtar file. Its header holds `arg: ARG` lines (arguments to
//! `cue export --out json`) and an optional `vendor: PATH` line (the tree
//! `tests/conformance/vendor/PATH` mounted at `cue.mod/pkg/PATH`). Sections
//! `in/PATH` are input files; either `expect/export.json` or
//! `expect/error` (normalized stderr) is the expectation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

mod export;
pub use export::export;

#[derive(Debug, Clone)]
pub struct Case<E = Expect> {
    /// Path under `cases/` without `.txtar`, e.g. `cue/eval/closedness`.
    pub id: String,
    /// Arguments after `cue export --out json`.
    pub args: Vec<String>,
    /// Input files (relative path, content), vendored files included.
    pub files: Vec<(String, String)>,
    pub expect: E,
}

impl Case {
    pub fn suite(&self) -> &str {
        self.id.split('/').next().unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub enum Expect {
    /// Exported JSON documents, in output order.
    Export(Vec<Value>),
    /// The oracle failed with this (normalized) stderr.
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
}

/// `tests/conformance` of this workspace.
pub fn corpus_dir() -> PathBuf {
    // A shared Cargo target can reuse this library across worktrees. Use the
    // running test's package directory, including for baseline writes.
    let package = std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
    package.join("../../tests/conformance")
}

/// Splits txtar text into (comment, sections).
pub fn parse_txtar(text: &str) -> (String, Vec<(String, String)>) {
    let mut comment = String::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches('\n').trim_end_matches('\r');
        if let Some(name) = bare.strip_prefix("-- ").and_then(|r| r.strip_suffix(" --")) {
            sections.push((name.to_owned(), String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
        } else {
            comment.push_str(line);
        }
    }
    (comment, sections)
}

/// Parses a stream of JSON documents.
pub fn parse_json_stream(text: &str) -> Result<Vec<Value>, String> {
    serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())
}

/// Loads one case file. `id` is its path under `cases/` without `.txtar`.
pub fn load_case(corpus: &Path, id: &str, text: &str) -> Result<Case, String> {
    let (input, expect) = load_input(corpus, id, text)?;
    let expect = expect.ok_or_else(|| format!("{id}: no expectation; run scripts/oracle.sh"))?;
    Ok(Case {
        id: input.id,
        args: input.args,
        files: input.files,
        expect,
    })
}

/// Read a benchmark or conformance input and its optional oracle result.
pub fn load_input(
    corpus: &Path,
    id: &str,
    text: &str,
) -> Result<(Case<()>, Option<Expect>), String> {
    let (comment, sections) = parse_txtar(text);
    let mut args = Vec::new();
    let mut files = Vec::new();
    for line in comment.lines() {
        if let Some(a) = line.strip_prefix("arg: ") {
            args.push(a.to_owned());
        } else if let Some(v) = line.strip_prefix("vendor: ") {
            let root = corpus.join("vendor").join(v);
            read_tree(&root, &root, &mut |rel, content| {
                files.push((format!("cue.mod/pkg/{v}/{rel}"), content));
            })
            .map_err(|e| format!("{id}: vendor {v}: {e}"))?;
        }
    }
    let mut expect = None;
    for (name, body) in sections {
        let e = match name.as_str() {
            n if n.starts_with("in/") => {
                files.push((n["in/".len()..].to_owned(), body));
                continue;
            }
            "expect/export.json" => {
                Expect::Export(parse_json_stream(&body).map_err(|e| format!("{id}: {e}"))?)
            }
            "expect/error" => Expect::Error(body),
            other => return Err(format!("{id}: unknown section {other}")),
        };
        if expect.replace(e).is_some() {
            return Err(format!("{id}: more than one expectation"));
        }
    }
    Ok((
        Case {
            id: id.to_owned(),
            args,
            files,
            expect: (),
        },
        expect,
    ))
}

/// Loads every case under `corpus/cases`, sorted by id.
pub fn load_corpus(corpus: &Path) -> Result<Vec<Case>, String> {
    let cases = corpus.join("cases");
    let mut out = Vec::new();
    let mut err = None;
    read_tree(&cases, &cases, &mut |rel, text| {
        if let Some(id) = rel.strip_suffix(".txtar") {
            match load_case(corpus, id, &text) {
                Ok(c) => out.push(c),
                Err(e) => {
                    err.get_or_insert(e);
                }
            }
        }
    })
    .map_err(|e| e.to_string())?;
    if let Some(e) = err {
        return Err(e);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn read_tree(root: &Path, dir: &Path, f: &mut dyn FnMut(String, String)) -> std::io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::path);
    for e in entries {
        let path = e.path();
        if e.file_type()?.is_dir() {
            read_tree(root, &path, f)?;
        } else {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel.to_string_lossy().replace('\\', "/");
            f(rel, fs::read_to_string(&path)?);
        }
    }
    Ok(())
}

/// JSON equality including field order and the exact spelling of numbers.
pub fn same_json(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| serde_json::to_string(x).ok() == serde_json::to_string(y).ok())
}

/// Compare one result. For error cases, the second value says whether the
/// messages agree exactly (after trimming); it is `None` for other cases.
pub fn compare(case: &Case, result: Result<Vec<Value>, String>) -> (Outcome, Option<bool>) {
    match (&case.expect, result) {
        (Expect::Export(want), Ok(got)) if same_json(want, &got) => (Outcome::Pass, None),
        (Expect::Export(want), Ok(got)) => (
            Outcome::Fail(format!(
                "export differs\nwant: {}\ngot:  {}",
                to_json(want),
                to_json(&got)
            )),
            None,
        ),
        (Expect::Export(_), Err(e)) => (Outcome::Fail(format!("unexpected error: {e}")), None),
        (Expect::Error(want), Err(got)) => (Outcome::Pass, Some(want.trim() == got.trim())),
        (Expect::Error(want), Ok(got)) => (
            Outcome::Fail(format!(
                "expected error: {}\ngot: {}",
                want.trim(),
                to_json(&got)
            )),
            None,
        ),
    }
}

fn to_json(v: &[Value]) -> String {
    v.iter()
        .map(|x| serde_json::to_string(x).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SuiteStats {
    pub total: usize,
    pub pass: usize,
    pub fail: usize,
    /// Error cases that passed, and how many of those match the message.
    pub errors_passed: usize,
    pub messages_agree: usize,
}

/// Result of running the whole corpus.
#[derive(Debug, Default)]
pub struct Report {
    pub suites: BTreeMap<String, SuiteStats>,
    pub passing: BTreeSet<String>,
    pub failures: Vec<(String, String)>,
    pub matching_messages: BTreeSet<String>,
    pub message_diffs: Vec<(String, String, String)>,
}

/// Runs every case and tallies the results per suite, in corpus order.
///
/// # Panics
///
/// If a worker thread panics.
pub fn run_corpus(cases: &[Case]) -> Report {
    // Cases are independent: run them on a few threads, keep the report in corpus order.
    // `CUECUE_JOBS` overrides the thread count (capped at 4 by default to bound memory).
    let jobs = std::env::var("CUECUE_JOBS")
        .ok()
        .and_then(|j| j.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(4)))
        .max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<_> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..jobs)
            .map(|_| {
                s.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(case) = cases.get(i) else { break };
                        let result = export(case);
                        let diff = match (&case.expect, &result) {
                            (Expect::Error(want), Err(got)) if want.trim() != got.trim() => {
                                Some((want.clone(), got.clone()))
                            }
                            _ => None,
                        };
                        out.push((i, compare(case, result), diff));
                    }
                    out
                })
            })
            .collect();
        let mut all: Vec<_> = workers
            .into_iter()
            .flat_map(|w| w.join().expect("corpus worker panicked"))
            .collect();
        all.sort_unstable_by_key(|(i, ..)| *i);
        all
    });

    let mut r = Report::default();
    for (i, (outcome, agree), diff) in results {
        let case = &cases[i];
        if let Some((want, got)) = diff {
            r.message_diffs.push((case.id.clone(), want, got));
        }
        let row = r.suites.entry(case.suite().to_owned()).or_default();
        row.total += 1;
        match outcome {
            Outcome::Pass => {
                row.pass += 1;
                r.passing.insert(case.id.clone());
            }
            Outcome::Fail(why) => {
                row.fail += 1;
                r.failures.push((case.id.clone(), why));
            }
        }
        if let Some(agree) = agree {
            if agree {
                r.matching_messages.insert(case.id.clone());
            }
            row.errors_passed += 1;
            row.messages_agree += usize::from(agree);
        }
    }
    r
}

impl Report {
    pub fn table(&self) -> String {
        let mut s = format!(
            "{:<8} {:>6} {:>6} {:>6} {:>12}\n",
            "suite", "total", "pass", "fail", "msg-agree"
        );
        for (suite, st) in &self.suites {
            let _ = writeln!(
                s,
                "{suite:<8} {:>6} {:>6} {:>6} {:>12}",
                st.total,
                st.pass,
                st.fail,
                format!("{}/{}", st.messages_agree, st.errors_passed)
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conformance_requires_an_oracle_result() {
        let input = "-- in/in.cue --\na: 2\n";
        assert!(load_case(Path::new(""), "missing", input).is_err());
        let skipped = format!("{input}-- expect/skip --\ntimeout\n");
        assert!(load_case(Path::new(""), "skipped", &skipped).is_err());
    }

    #[test]
    fn txtar_sections() {
        let (c, s) =
            parse_txtar("arg: -e\narg: x\n-- in/a.cue --\nx: 1\n-- expect/error --\nboom\n");
        assert_eq!(c, "arg: -e\narg: x\n");
        assert_eq!(s[0], ("in/a.cue".into(), "x: 1\n".into()));
        assert_eq!(s[1], ("expect/error".into(), "boom\n".into()));
    }

    #[test]
    fn json_order_and_numbers_matter() {
        let a = parse_json_stream(r#"{"a": 1.0, "b": 2}"#).unwrap_or_default();
        let b = parse_json_stream(r#"{"b": 2, "a": 1.0}"#).unwrap_or_default();
        let c = parse_json_stream(r#"{"a": 1, "b": 2}"#).unwrap_or_default();
        assert!(same_json(&a, &a));
        assert!(!same_json(&a, &b));
        assert!(!same_json(&a, &c));
    }
}
