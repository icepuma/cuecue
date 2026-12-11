//! Differential edge cases per package. Each case in `data/differential.json` is one field;
//! `want` is the output of `cue export --out json` (v0.18.0) on `src`. A case listed in `KNOWN`
//! may fail; any other failure is a regression, and a known case that passes should leave the
//! list.

#[path = "common/eval.rs"]
mod common;

use std::collections::BTreeMap;

use serde_json::Value;

/// `pkg.field` cases that fail because of evaluator gaps (see the crate report).
const KNOWN: &[&str] = &[
    // A one-parameter validator called with its argument is not a call in the evaluator.
    "json.c", "list.o",
];

#[test]
fn differential() {
    let text = include_str!("data/differential.json");
    let cases: Vec<Value> = serde_json::from_str(text).expect("valid case file");
    let mut by_pkg: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut unexpected = Vec::new();
    let mut fixed = Vec::new();
    for c in &cases {
        let pkg = c["pkg"].as_str().unwrap_or_default();
        let field = c["field"].as_str().unwrap_or_default();
        let src = c["src"].as_str().unwrap_or_default();
        let want: Value = serde_json::from_str(c["want"].as_str().unwrap_or_default())
            .expect("valid expectation");
        let got = common::export(src)
            .and_then(|j| serde_json::from_str::<Value>(&j).map_err(|e| e.to_string()));
        // Compare the text: field order and number spelling matter.
        let ok = matches!(&got, Ok(g) if serde_json::to_string(g).ok() == serde_json::to_string(&want).ok());
        let id = format!("{pkg}.{field}");
        let row = by_pkg.entry(pkg.to_owned()).or_default();
        row.0 += 1;
        row.1 += usize::from(ok);
        let known = KNOWN.contains(&id.as_str());
        if !ok && !known {
            unexpected.push(format!(
                "{id}:\n  src:  {src}  want: {want}\n  got:  {got:?}"
            ));
        } else if ok && known {
            fixed.push(id);
        }
    }
    for (p, (t, ok)) in &by_pkg {
        println!("{p:<10} {ok:>3}/{t}");
    }
    for f in &fixed {
        println!("now passing, remove from KNOWN: {f}");
    }
    assert!(unexpected.is_empty(), "{}", unexpected.join("\n"));
}
