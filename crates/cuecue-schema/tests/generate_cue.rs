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
    let only = std::env::var("CUECUE_SCHEMA_ONLY").ok();
    for (name, comment, sections) in common::archives("generate") {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let want = common::section(&sections, "out/generate-v3/schema")
            .unwrap_or_else(|| panic!("missing schema oracle for {name}"));
        total += 1;
        let ctx = RefCell::new(Context::new());
        let fs = common::fs(&sections);
        let root = common::load(&mut ctx.borrow_mut(), &fs, &sections);
        let resolve = common::resolver(&ctx, &fs);
        let got = root.and_then(|root| {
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
            generate::generate(&CueValue::new(&ctx, root, v).with_resolver(&resolve), &cfg)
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
    assert!(
        only.is_some() || total >= MIN_INPUTS,
        "missing inputs: {total} < {MIN_INPUTS}"
    );
    assert!(total > 0);
    assert_eq!(pass, total, "mismatches: {failed:?}");
}

/// All upstream inputs plus the overlapping list patterns regression.
const MIN_INPUTS: usize = 37;

/// Go's `TestGenerateMany`: two roots sharing one definition.
#[test]
fn generate_many_shares_definitions() {
    let ctx = RefCell::new(Context::new());
    let root = ctx
        .borrow_mut()
        .compile_str(
            "in.cue",
            "#Address: {street: string, city: string}\n#Person: {name: string, home: #Address, work: #Address}\n#Company: {name: string, address: #Address}\n",
        )
        .unwrap();
    let get = |p: &str| CueValue::new(&ctx, root, ctx.borrow_mut().lookup(root, p).unwrap());
    let mut cfg = GenerateConfig::default();
    cfg.version = Version::OpenApi;
    let (exprs, shared) = generate::generate_many(
        &[get("#Person"), get("#Company")],
        "#/components/schemas",
        &cfg,
    )
    .unwrap();
    assert_eq!(shared.keys().collect::<Vec<_>>(), ["Address"]);
    let got = format!(
        "\n-- expr-0 --\n{}\n-- expr-1 --\n{}",
        exprs[0].trim_end(),
        exprs[1].trim_end()
    );
    assert_eq!(
        got,
        r##"
-- expr-0 --
{
	type:                 "object"
	additionalProperties: false
	properties: {
		home: $ref: "#/components/schemas/Address"
		name: type: "string"
		work: $ref: "#/components/schemas/Address"
	}
	required: ["home", "name", "work"]
}
-- expr-1 --
{
	type:                 "object"
	additionalProperties: false
	properties: {
		address: $ref: "#/components/schemas/Address"
		name: type:    "string"
	}
	required: ["address", "name"]
}"##
    );
}
