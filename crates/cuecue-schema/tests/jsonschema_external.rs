//! Differential test over the JSON-Schema-Test-Suite schemas Go CUE v0.18.0 vendors in
//! `encoding/jsonschema/testdata/external`. `tests/data/jsonschema/external.jsonl` holds,
//! per schema, Go's `jsonschema.Extract` result (`StrictFeatures`, the suite's draft as
//! default version) formatted by `format.Node`, or its error; `external_gen.go.txt` is the
//! program that wrote it.
//!
//! `CUECUE_SCHEMA_FAILURES=1` prints each disagreement.

#![allow(clippy::unwrap_used, clippy::panic)]

use cuecue_encoding::FileId;
use cuecue_schema::jsonschema::{self, Config, Version};

#[test]
fn go_external_suite() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/jsonschema/external.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let show = std::env::var_os("CUECUE_SCHEMA_FAILURES").is_some();
    let (mut total, mut pass, mut err_total, mut err_pass) = (0, 0, 0, 0);
    let mut failed = Vec::new();
    for line in text.lines() {
        let data = cuecue_encoding::json::decode(line, FileId(0)).unwrap();
        let root = data.root().unwrap();
        let field = |k: &str| {
            root.entries()
                .find(|(key, _)| key.as_str() == Some(k))
                .and_then(|(_, v)| v.as_str())
        };
        let version = match field("version").unwrap() {
            "draft4" => Version::Draft4,
            "draft6" => Version::Draft6,
            "draft7" => Version::Draft7,
            "draft2019-09" => Version::Draft2019_09,
            _ => Version::Draft2020_12,
        };
        let mut cfg = Config::default();
        cfg.strict_features = true;
        cfg.default_version = version;
        let got = match jsonschema::extract_str("schema.json", field("schema").unwrap(), &cfg) {
            Ok(s) => Ok(s),
            Err(e) => Err(e.to_string()),
        };
        let want = match (field("cue"), field("error")) {
            (Some(c), _) => Ok(c.to_owned()),
            (_, Some(e)) => Err(e.to_owned()),
            _ => panic!("bad line {line}"),
        };
        total += 1;
        if want.is_err() {
            err_total += 1;
        }
        if got == want {
            pass += 1;
            if want.is_err() {
                err_pass += 1;
            }
        } else {
            let name = format!(
                "{} / {}",
                field("file").unwrap(),
                field("description").unwrap()
            );
            if show {
                eprintln!("=== {name}\n--- want\n{want:?}\n--- got\n{got:?}");
            }
            failed.push(name);
        }
    }
    eprintln!(
        "external suite: {pass}/{total} agree ({err_pass}/{err_total} of Go's extract errors)"
    );
    assert_eq!(failed, Vec::<String>::new());
}
