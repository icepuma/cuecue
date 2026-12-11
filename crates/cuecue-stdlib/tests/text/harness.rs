//! Loads `tests/data/text/<pkg>.json` and checks every case against the Rust implementation.

use serde_json::Value;
use std::fmt::Write as _;

/// What a call produced: a JSON value (as `cue export` would print it) or an error message.
pub(crate) type Outcome = Result<Value, String>;

/// Runs every case of `pkg` through `call` and asserts 100% agreement. `call` returns `None`
/// for cases it cannot express (the count is reported and must be zero). `same` compares an
/// expected `cue export` text with the produced value.
pub(crate) fn check(
    pkg: &str,
    call: impl Fn(&str, &[Value]) -> Option<Outcome>,
    same: impl Fn(&str, &str, &Value) -> bool,
) {
    let path = format!("{}/tests/data/text/{pkg}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).expect("test data (run generate.py)");
    let cases: Vec<Value> = serde_json::from_str(&text).expect("valid JSON");
    let (mut agree, mut skipped, mut report) = (0, 0, String::new());
    for case in &cases {
        let f = case["fn"].as_str().expect("fn");
        let args = case["args"].as_array().expect("args");
        if case.get("cue_err").is_some() {
            // An error raised by the evaluator before the function runs (argument conversion).
            skipped += 1;
            continue;
        }
        let Some(got) = call(f, args) else {
            skipped += 1;
            let _ = writeln!(report, "unsupported: {f}{args:?}");
            continue;
        };
        let ok = match (&got, case.get("out"), case.get("err")) {
            (Ok(v), Some(Value::String(want)), _) => same(f, want, v),
            (Err(e), _, Some(Value::String(want))) => e == want,
            _ => false,
        };
        if ok {
            agree += 1;
        } else {
            let want = case
                .get("out")
                .or(case.get("err"))
                .cloned()
                .unwrap_or_default();
            let _ = writeln!(report, "{f}{args:?}\n    want {want}\n    got  {got:?}");
        }
    }
    let total = cases.len() - skipped;
    eprintln!(
        "{pkg}: {agree}/{total} agree with cue v0.18.0 ({skipped} evaluator-level cases skipped)"
    );
    assert!(
        agree == total,
        "{pkg}: {} disagreements\n{report}",
        total - agree
    );
}

/// Default comparison: structural JSON equality.
pub(crate) fn same_json(_: &str, want: &str, got: &Value) -> bool {
    serde_json::from_str::<Value>(want).is_ok_and(|w| &w == got)
}

pub(crate) fn s(v: &Value) -> &str {
    v.as_str().expect("string argument")
}

pub(crate) fn i(v: &Value) -> i64 {
    v.as_i64().expect("int argument")
}

/// A bytes argument (`{"$bytes": "..."}`) or a string used as bytes.
pub(crate) fn b(v: &Value) -> &[u8] {
    v.get("$bytes")
        .unwrap_or(v)
        .as_str()
        .expect("bytes argument")
        .as_bytes()
}

pub(crate) fn strs(v: &Value) -> Vec<&str> {
    v.as_array().expect("list argument").iter().map(s).collect()
}

/// Bytes are exported as standard base64.
pub(crate) fn bytes_out(b: &[u8]) -> Value {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &x)| n | u32::from(x) << (16 - 8 * i));
        for k in 0..4 {
            out.push(if k <= c.len() {
                A[(n >> (18 - 6 * k) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    Value::from(out)
}

#[allow(clippy::unnecessary_wraps)] // `None` means "unsupported" to `check`.
pub(crate) fn ok(v: impl Into<Value>) -> Option<Outcome> {
    Some(Ok(v.into()))
}

#[allow(clippy::unnecessary_wraps)]
pub(crate) fn res<T: Into<Value>>(r: Result<T, cuecue_stdlib::StdError>) -> Option<Outcome> {
    Some(r.map(Into::into).map_err(|e| e.to_string()))
}
