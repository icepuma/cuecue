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
    let (_, v3) = common::parse_txtar(include_str!("data/openapi/generate-v3.txtar"));
    for (name, comment, sections) in common::archives("openapi/generate") {
        let exact_err = common::section(&v3, &format!("{name}/error"));
        let want = common::section(&v3, &format!("{name}/out.json"))
            .or_else(|| common::section(&sections, "out/TestGenerateOpenAPI-v3/out.json"))
            .or_else(|| common::section(&sections, "out/TestGenerateOpenAPI/out.json"));
        let expect_err = common::tag(&comment, "ExpectError");
        assert!(
            want.is_some() || expect_err.is_some(),
            "missing oracle for {name}"
        );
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
        let ok = if let Some(err) = exact_err {
            got.as_deref().err().is_some_and(|g| g == err.trim_end())
        } else {
            match (expect_err, want, &got) {
                (Some(e), _, Err(g)) => g.contains(e),
                (None, Some(w), Ok(g)) => g.trim_end() == w.trim_end(),
                _ => false,
            }
        };
        if ok {
            pass += 1;
        } else {
            if show {
                eprintln!(
                    "=== {name}\n--- want\n{}\n--- got\n{got:?}",
                    exact_err.or(want).or(expect_err).unwrap_or("")
                );
            }
            failed.push(name);
        }
    }
    eprintln!("openapi generate (via cuecue): {pass}/{total} agree; failing: {failed:?}");
    assert_eq!(pass, total, "failed: {failed:?}");
}

#[test]
fn filters_use_go_regexp_syntax() {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "#N: int & >=3 & <=7").unwrap();
    let ctx = RefCell::new(ctx);
    let value = CueValue::new(&ctx, root, root);
    let mut cfg = GenConfig::default();
    let full = openapi::generate(&value, &cfg).unwrap();
    assert!(full.contains("minimum") && full.contains("maximum"));
    cfg.field_filter = "^Schema/m(in|ax)im[u]m$".into();
    let filtered = openapi::generate(&value, &cfg).unwrap();
    assert!(!filtered.contains("minimum") && !filtered.contains("maximum"));
    cfg.field_filter = "(?i)^TYPE$".into();
    assert_eq!(
        openapi::generate(&value, &cfg).err().unwrap().to_string(),
        "field filter may not exclude \"type\""
    );
    cfg.field_filter = "[".into();
    assert_eq!(
        openapi::generate(&value, &cfg).err().unwrap().to_string(),
        "invalid field filter: error parsing regexp: missing closing ]: `[`"
    );
}
