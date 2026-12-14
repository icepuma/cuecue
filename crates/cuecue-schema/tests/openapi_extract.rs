//! Differential test of `OpenAPI` import against Go CUE v0.18.0's `openapi.Extract`.
//! `tests/data/openapi/extract.jsonl` holds, for each `OpenAPI` document in Go's
//! `encoding/openapi/testdata` (plus a few edge cases), Go's output with and without a
//! package name, formatted by `format.Node`, or its error; `extract_gen.go.txt` wrote it.
//!
//! `CUECUE_SCHEMA_FAILURES=1` prints each disagreement.

#![allow(clippy::unwrap_used, clippy::panic)]

use cuecue_encoding::FileId;
use cuecue_schema::openapi::{self, Config};

#[test]
fn go_openapi_extract() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/openapi/extract.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let show = std::env::var_os("CUECUE_SCHEMA_FAILURES").is_some();
    let (mut total, mut pass) = (0, 0);
    let mut failed = Vec::new();
    for line in text.lines() {
        let data = cuecue_encoding::json::decode(line, FileId(0)).unwrap();
        let root = data.root().unwrap();
        let field = |k: &str| {
            root.entries()
                .find(|(key, _)| key.as_str() == Some(k))
                .and_then(|(_, v)| v.as_str())
        };
        let name = field("name").unwrap();
        let cfg = Config {
            pkg_name: field("pkg").unwrap().to_owned(),
            ..Config::default()
        };
        let got =
            openapi::extract_str(name, field("input").unwrap(), &cfg).map_err(|e| e.to_string());
        let want = match (field("cue"), field("error")) {
            (Some(c), _) => Ok(c.to_owned()),
            (_, Some(e)) => Err(e.to_owned()),
            _ => panic!("bad line {line}"),
        };
        total += 1;
        if got == want {
            pass += 1;
        } else {
            let name = format!("{name} (pkg {:?})", cfg.pkg_name);
            if show {
                eprintln!("=== {name}\n--- want\n{want:?}\n--- got\n{got:?}");
            }
            failed.push(name);
        }
    }
    eprintln!("openapi extract: {pass}/{total} agree");
    assert_eq!(failed, Vec::<String>::new());
}
