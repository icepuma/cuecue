//! Differential test of JSON Schema generation from evaluated CUE (through the `cuecue`
//! facade) against Go CUE v0.18.0's `encoding/jsonschema/testdata/generate` goldens.
//!
//! `CUECUE_SCHEMA_FAILURES=1` prints each disagreement.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::cell::RefCell;

use cuecue::Context;
use cuecue_schema::cue::CueValue;
use cuecue_schema::generate::{self, GenerateConfig};
use cuecue_schema::jsonschema::Version;

#[test]
fn go_testdata_generate() {
    let show = std::env::var_os("CUECUE_SCHEMA_FAILURES").is_some();
    let (mut total, mut pass) = (0, 0);
    let mut failed = Vec::new();
    for (name, comment, sections) in common::archives("generate") {
        let Some(want) = common::section(&sections, "out/generate-v3/schema") else {
            continue;
        };
        let src = common::section(&sections, "test.cue").unwrap_or("");
        total += 1;
        let ctx = RefCell::new(Context::new());
        let root = ctx.borrow_mut().compile_str("test.cue", src);
        let got = root.map_err(|e| e.to_string()).and_then(|root| {
            let v = match common::tag(&comment, "path") {
                Some(p) => ctx.borrow_mut().lookup(root, p).ok_or("no such path")?,
                None => root,
            };
            let mut cfg = GenerateConfig::default();
            cfg.version = match common::tag(&comment, "version") {
                Some("openapi") => Version::OpenApi,
                Some("draft7") => Version::Draft7,
                _ => Version::Draft2020_12,
            };
            cfg.explicit_open = common::tag(&comment, "explicitOpen").is_some();
            generate::generate(&CueValue::new(&ctx, root, v), &cfg)
        });
        if got.as_deref().map(str::trim_end) == Ok(want.trim_end()) {
            pass += 1;
        } else {
            if show {
                eprintln!("=== {name}\n--- want\n{want}\n--- got\n{got:?}");
            }
            failed.push(name);
        }
    }
    eprintln!("generate (via cuecue): {pass}/{total} agree; failing: {failed:?}");
    assert!(pass >= KNOWN_PASSING, "regressed: {pass} < {KNOWN_PASSING}");
}

/// Ratchet: raise as the facade and generator close gaps.
const KNOWN_PASSING: usize = 23;
