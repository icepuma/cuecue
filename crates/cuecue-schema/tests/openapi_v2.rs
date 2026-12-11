//! Differential test of whole-document `OpenAPI` conversion (`openapi::v2`) against Go CUE
//! v0.18.0's `encoding/openapi/testdata/v2_*.txtar` (`TestExtractV2` and the `#v2` cases of
//! `TestGenerateOpenAPI`).
//!
//! `CUECUE_SCHEMA_FAILURES=1` prints each disagreement.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use cuecue::Context;
use cuecue_schema::openapi::v2::{self, ExtractConfig, Version};

fn version(comment: &str) -> Version {
    match common::tag(comment, "Version") {
        Some("3.0") => Version::V3_0,
        Some("3.1") => Version::V3_1,
        Some("crd") => Version::KubernetesCrd,
        _ => Version::Unknown,
    }
}

/// Go's harness checks that the error message contains the expected text.
fn agrees(expect_err: Option<&str>, want: Option<&str>, got: &Result<String, String>) -> bool {
    match (expect_err, want, got) {
        (Some(e), _, Err(g)) => g.contains(e),
        (None, Some(w), Ok(g)) => g.trim_end() == w.trim_end(),
        _ => false,
    }
}

#[test]
fn go_testdata_openapi_extract_v2() {
    let show = std::env::var_os("CUECUE_SCHEMA_FAILURES").is_some();
    let (mut total, mut pass) = (0, 0);
    let mut failed = Vec::new();
    for (name, comment, sections) in common::archives("openapi/v2") {
        if common::tag(&comment, "extractv2").is_none() {
            continue;
        }
        total += 1;
        let want = common::section(&sections, "out/TestExtractV2-v3/out.cue")
            .or_else(|| common::section(&sections, "out/TestExtractV2/out.cue"));
        let expect_err = common::tag(&comment, "ExpectError");
        // Go's harness extracts from the evaluated CUE data, whose positions put a field per
        // line as in.cue does. Block YAML carries the same data and layout; JSON would not, as
        // Go's JSON decoder reflows short objects onto one line.
        let mut ctx = Context::new();
        let fs = common::fs(&sections);
        let got = common::load(&mut ctx, &fs, &sections).and_then(|v| {
            let json = ctx.export_json(v).map_err(|e| e.to_string())?;
            let data = cuecue_encoding::json::decode(&json, cuecue_encoding::FileId(0)).unwrap();
            let yaml = cuecue_encoding::yaml::encode(data.root().unwrap(), false);
            let cfg = ExtractConfig {
                version: version(&comment),
                ..ExtractConfig::default()
            };
            v2::extract_str("in.yaml", &yaml, &cfg).map_err(|e| e.to_string())
        });
        if agrees(expect_err, want, &got) {
            pass += 1;
        } else {
            if show {
                eprintln!(
                    "=== {name}\n--- want\n{}\n--- got\n{}",
                    want.or(expect_err).unwrap_or(""),
                    got.as_ref().unwrap_or_else(|e| e)
                );
            }
            failed.push(name);
        }
    }
    eprintln!("openapi extract v2: {pass}/{total} agree; failing: {failed:?}");
    assert!(
        pass >= KNOWN_PASSING_EXTRACT,
        "regressed: {pass} < {KNOWN_PASSING_EXTRACT}"
    );
}

/// Ratchets: raise as gaps close.
const KNOWN_PASSING_EXTRACT: usize = 13;
