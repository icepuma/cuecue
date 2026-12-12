//! Differential test of `OpenAPI` generation from evaluated CUE (through the `cuecue`
//! facade) against Go CUE v0.18.0's `encoding/openapi/testdata` (`TestGenerateOpenAPI`).
//!
//! `CUECUE_SCHEMA_FAILURES=1` prints each disagreement.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::cell::RefCell;

use cuecue::Context;
use cuecue_schema::cue::CueValue;
use cuecue_schema::jsonschema::CuePath;
use cuecue_schema::openapi::{self, GenConfig};

fn to_upper(p: &CuePath) -> String {
    p.0.iter()
        .map(|s| s.to_string().trim_start_matches('#').to_uppercase())
        .collect::<Vec<_>>()
        .join("_")
}

fn exclude_excluded(p: &CuePath) -> String {
    if p.0
        .first()
        .is_some_and(|s| s.to_string().starts_with("#Excluded"))
    {
        return String::new();
    }
    p.to_string().trim_start_matches('#').to_owned()
}

#[test]
fn go_testdata_openapi_generate() {
    let show = std::env::var_os("CUECUE_SCHEMA_FAILURES").is_some();
    let (mut total, mut pass) = (0, 0);
    let mut failed = Vec::new();
    for (name, comment, sections) in common::archives("openapi/generate") {
        let want = common::section(&sections, "out/TestGenerateOpenAPI-v3/out.json")
            .or_else(|| common::section(&sections, "out/TestGenerateOpenAPI/out.json"));
        let expect_err = common::tag(&comment, "ExpectError");
        // Go's default evaluator (evalv3) skips these.
        if (want.is_none() && expect_err.is_none()) || common::tag(&comment, "skip-v3").is_some() {
            continue;
        }
        total += 1;
        let ctx = RefCell::new(Context::new());
        let mut fs = common::fs(&sections);
        // Go's harness loads every archive inside testdata, beside its shared cue.mod.
        for f in [
            "cue.mod/module.cue",
            "cue.mod/pkg/mod.test/blocks/blocks.cue",
        ] {
            if !sections.iter().any(|(n, _)| n.starts_with("cue.mod/")) {
                let p = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/openapi/generate/");
                fs.insert(
                    f.to_owned(),
                    std::fs::read_to_string(format!("{p}{f}")).unwrap(),
                );
            }
        }
        let root = common::load(&mut ctx.borrow_mut(), &fs, &sections);
        let resolve = common::resolver(&ctx, &fs);
        let got = root.and_then(|root| {
            let mut cfg = GenConfig::default();
            cfg.expand_references = common::tag(&comment, "ExpandReferences").is_some();
            cfg.field_filter = common::tag(&comment, "FieldFilter")
                .unwrap_or("")
                .to_owned();
            cfg.version = common::tag(&comment, "Version").unwrap_or("").to_owned();
            match common::tag(&comment, "NameFunc") {
                Some("toUpper") => cfg.name_func = Some(Box::new(to_upper)),
                Some("excludeExcluded") => cfg.name_func = Some(Box::new(exclude_excluded)),
                _ => {}
            }
            if common::tag(&comment, "DescriptionFunc") == Some("randomish") {
                cfg.description_func = Some(Box::new(|_: &[String]| {
                    "Randomly picked description from a set of size one.".to_owned()
                }));
            }
            openapi::generate(
                &CueValue::new(&ctx, root, root).with_resolver(&resolve),
                &cfg,
            )
            .map_err(|e| e.to_string())
        });
        let ok = match (expect_err, want, &got) {
            (Some(e), _, Err(g)) => g.contains(e),
            (None, Some(w), Ok(g)) => g.trim_end() == w.trim_end(),
            _ => false,
        };
        if ok {
            pass += 1;
        } else {
            if show {
                eprintln!(
                    "=== {name}\n--- want\n{}\n--- got\n{got:?}",
                    want.or(expect_err).unwrap_or("")
                );
            }
            failed.push(name);
        }
    }
    eprintln!("openapi generate (via cuecue): {pass}/{total} agree; failing: {failed:?}");
    assert!(pass >= KNOWN_PASSING, "regressed: {pass} < {KNOWN_PASSING}");
}

/// Ratchet: raise as the facade and generator close gaps.
const KNOWN_PASSING: usize = 29;
