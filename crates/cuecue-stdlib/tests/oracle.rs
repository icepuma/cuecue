//! Differential tests against `cue` v0.18.0: `tests/oracle/*.jsonl` hold calls and the oracle's
//! results, generated once by `tests/oracle/gen.py`.
#![allow(clippy::panic, clippy::unwrap_used)] // test harness: malformed fixtures should abort loudly

#[path = "support/export.rs"]
mod export;
use cuecue_stdlib::StdError;
use serde_json::{Value, json};

#[path = "oracle/common.rs"]
mod common;
#[path = "oracle/crypto.rs"]
mod crypto;
#[path = "oracle/encoding.rs"]
mod encoding;
#[path = "oracle/math.rs"]
mod math;
#[path = "oracle/net.rs"]
mod net;
#[path = "oracle/uuid.rs"]
mod uuid;

fn call(name: &str, a: &[Value]) -> Result<Value, StdError> {
    None.or_else(|| encoding::call(name, a))
        .or_else(|| crypto::call(name, a))
        .or_else(|| net::call(name, a))
        .or_else(|| math::call(name, a))
        .or_else(|| uuid::call(name, a))
        .unwrap_or_else(|| panic!("no dispatch for {name}"))
}

fn check(pkg: &str) {
    let path = format!("{}/tests/oracle/{pkg}.jsonl", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let (mut total, mut bad) = (0, Vec::new());
    for line in text.lines() {
        let rec: Value = serde_json::from_str(line).expect("valid jsonl");
        total += 1;
        let name = rec["fn"].as_str().expect("fn");
        let args = rec["args"].as_array().expect("args");
        if let Some(want) = rec["cue_err"].as_str() {
            let (package, function) = name.split_once('.').expect("package.function");
            let got = export::call(package, function, args);
            if got.as_ref().err().map(String::as_str) != Some(want) {
                bad.push(format!("{line}\n    got {got:?}"));
            }
            continue;
        }
        let got = call(name, args);
        let ok = match (&got, rec.get("ok"), rec.get("err")) {
            (Ok(v), Some(want), _) => same(v, want),
            (Err(e), _, Some(want)) => e.message() == want.as_str().unwrap_or_default(),
            _ => false,
        };
        if !ok {
            let got = got.map_or_else(
                |e: StdError| json!({ "err": e.message() }),
                |v| json!({ "ok": v }),
            );
            bad.push(format!("{line}\n    got {got}"));
        }
    }
    eprintln!("{pkg}: {}/{total} agree", total - bad.len());
    assert!(
        bad.is_empty(),
        "{pkg}: {} of {total} disagree:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// JSON equality, with numbers compared by value (floats as `f64`).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x.to_string() == y.to_string()
                || (x.as_f64().is_some_and(|f| Some(f) == y.as_f64())
                    && (!x.is_i64() || !y.is_i64()))
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn encoding() {
    check("encoding");
}

#[test]
fn crypto() {
    check("crypto");
}

#[test]
fn net() {
    check("net");
}

#[test]
fn uuid() {
    check("uuid");
}

#[test]
fn math() {
    check("math");
}

#[test]
fn bits() {
    check("bits");
}
