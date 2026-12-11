//! Conformance: every `.cue` section of the upstream CUE v0.18.0 testdata must be accepted or
//! rejected exactly as `cue fmt` does. Expectations live in `data/upstream.txtar`, regenerated
//! by `data/gen_upstream.py`.

use cuecue_syntax::{FileId, parse_file};

/// Cases `cue fmt` rejects for reasons outside the parser (package loading checks).
const NOT_SYNTAX: &[&str] = &[
    // `@tag` validation in cue/load.
    "cmd/cue/cmd/testdata/script/injecterr.txtar/test.cue",
    // Import path checks in cue/load and cue/build ("empty import path").
    "cmd/cue/cmd/testdata/script/issue174.txtar/issue174/issue174.cue",
];

#[test]
fn upstream_conformance() {
    let data = include_str!("data/upstream.txtar");
    let mut cases = Vec::new();
    let mut cur: Option<(&str, &str, usize)> = None;
    let mut offset = 0;
    for line in data.split_inclusive('\n') {
        let t = line.trim_end();
        if let Some(h) = t.strip_prefix("-- ").and_then(|h| h.strip_suffix(" --")) {
            if let Some((res, name, start)) = cur.take() {
                cases.push((res, name, &data[start..offset]));
            }
            let (res, name) = h.split_once(' ').expect("header");
            cur = Some((res, name, offset + line.len()));
        }
        offset += line.len();
    }
    if let Some((res, name, start)) = cur {
        cases.push((res, name, &data[start..]));
    }

    let mut mismatches = Vec::new();
    for &(want, name, src) in &cases {
        let r = parse_file(src, FileId(0));
        let got = if r.diagnostics.is_empty() {
            "ok"
        } else {
            "err"
        };
        if got != want && !NOT_SYNTAX.contains(&name) {
            mismatches.push(format!(
                "{name}: cue {want}, cuecue {got}: {:?}",
                r.diagnostics
            ));
        }
    }
    let agree = cases.len() - mismatches.len();
    eprintln!(
        "upstream conformance: {agree}/{} agree ({} known non-syntax cases excluded)",
        cases.len(),
        NOT_SYNTAX.len()
    );
    assert!(cases.len() > 2000, "corpus too small: {}", cases.len());
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}
