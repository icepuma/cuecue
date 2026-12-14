//! Differential tests of `time`, `text/template` and `text/tabwriter` against `cue` v0.18.0:
//! `tests/oracle_tt/*.jsonl` hold calls and the oracle's results, generated once by
//! `TZ=UTC tests/oracle_tt/gen.py`.
#![allow(clippy::panic, clippy::unwrap_used)] // test harness: malformed fixtures should abort loudly

use std::collections::BTreeMap;

use cuecue_stdlib::template::Data;
use cuecue_stdlib::{StdError, tabwriter, template, time};
use serde_json::{Value, json};

fn big(v: &Value) -> Option<&str> {
    v.as_object()?.get("$int")?.as_str()
}

fn bytes(v: &Value) -> Option<Vec<u8>> {
    let hex = v.as_object()?.get("$b")?.as_str()?;
    Some(
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect(),
    )
}

fn data(v: &Value) -> Data {
    if let Some(b) = bytes(v) {
        return Data::Bytes(b);
    }
    if let Some(n) = big(v) {
        return n
            .parse::<i64>()
            .map_or_else(|_| Data::BigInt(n.parse().unwrap()), Data::Int);
    }
    match v {
        Value::Null => Data::Null,
        Value::Bool(b) => Data::Bool(*b),
        // CUE has no negative zero.
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Data::Float(n.as_f64().unwrap() + 0.0), Data::Int),
        Value::String(s) => Data::String(s.clone()),
        Value::Array(a) => Data::List(a.iter().map(data).collect()),
        Value::Object(o) => Data::Map(
            o.iter()
                .map(|(k, v)| (k.clone(), data(v)))
                .collect::<BTreeMap<_, _>>(),
        ),
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn i(v: &Value) -> i64 {
    v.as_i64().unwrap()
}

fn int(n: i128) -> Value {
    i64::try_from(n).map_or_else(|_| json!({ "$int": n.to_string() }), |n| json!(n))
}

fn call(name: &str, a: &[Value]) -> Result<Value, StdError> {
    Ok(match name {
        "time.Time" => time::time(s(&a[0])).map(|()| a[0].clone())?,
        "time.Format" => time::format(s(&a[0]), s(&a[1])).map(|()| json!(true))?,
        "time.Duration" => time::duration(s(&a[0])).map(|()| a[0].clone())?,
        "time.FormatString" => json!(time::format_string(s(&a[0]), s(&a[1]))?),
        "time.Parse" => json!(time::parse(s(&a[0]), s(&a[1]))?),
        "time.Unix" => json!(time::unix(i(&a[0]), i(&a[1]))),
        "time.ToUnix" => json!(time::to_unix(s(&a[0]))?),
        "time.ToUnixNano" => int(time::to_unix_nano(s(&a[0]))?),
        "time.Split" => {
            let p = time::split(s(&a[0]))?;
            json!({"year": p.year, "month": p.month, "day": p.day, "hour": p.hour,
                   "minute": p.minute, "second": p.second, "nanosecond": p.nanosecond})
        }
        "time.FormatDuration" => json!(time::format_duration(i(&a[0]))),
        "time.ParseDuration" => json!(time::parse_duration(s(&a[0]))?),
        "template.Execute" => json!(template::execute(s(&a[0]), &data(&a[1]))?),
        "template.HTMLEscape" => json!(template::html_escape(s(&a[0]))),
        "template.JSEscape" => json!(template::js_escape(s(&a[0]))),
        "tabwriter.Write" => json!(match &a[0] {
            Value::String(t) => tabwriter::write(t.as_bytes()),
            Value::Array(l) => tabwriter::write_lines(&l.iter().map(s).collect::<Vec<_>>()),
            b => tabwriter::write(&bytes(b).unwrap()),
        }),
        _ => panic!("no dispatch for {name}"),
    })
}

fn check(pkg: &str) {
    let path = format!("{}/tests/oracle_tt/{pkg}.jsonl", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let (mut total, mut bad) = (0, Vec::new());
    for line in text.lines() {
        let rec: Value = serde_json::from_str(line).expect("valid jsonl");
        // The Go process used a different address. Compare with the exact
        // address of the live input, keeping the oracle's formatting.
        if rec["args"][0] == r#"{{printf "%p" .}}"#
            && rec["ok"].as_str().is_some_and(|s| s.starts_with("0x"))
        {
            let input = data(&rec["args"][1]);
            let want = match &input {
                Data::List(v) => format!("{:p}", v.as_ptr()),
                Data::Bytes(v) => format!("{:p}", v.as_ptr()),
                Data::Map(v) => format!("{v:p}"),
                Data::BigInt(v) => format!("{v:p}"),
                _ => panic!("unexpected pointer fixture {line}"),
            };
            let got = template::execute(s(&rec["args"][0]), &input);
            assert_eq!(got.expect("printf"), want, "{line}");
            total += 1;
            continue;
        }
        let args = rec["args"].as_array().expect("args");
        total += 1;
        let got = call(rec["fn"].as_str().expect("fn"), args);
        let ok = match (&got, rec.get("ok"), rec.get("err")) {
            (Ok(v), Some(want), _) => v == want,
            (Err(e), _, Some(want)) => e.message() == want.as_str().unwrap_or_default(),
            _ => false,
        };
        if !ok {
            let got = got.map_or_else(|e| json!({ "err": e.message() }), |v| json!({ "ok": v }));
            bad.push(format!("{line}\n    got {got}"));
        }
    }
    eprintln!("{pkg}: {}/{total} agree", total - bad.len());
    let shown: Vec<_> = bad.iter().take(100).collect();
    assert!(
        bad.is_empty(),
        "{pkg}: {} of {total} disagree:\n{}",
        bad.len(),
        shown
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// Go caches Local on first use. Isolate each time zone in its own process.
fn in_zone(test: &str, tz: &str, run: impl FnOnce()) {
    if std::env::var("TZ").as_deref() == Ok(tz) {
        run();
    } else {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env("TZ", tz)
            .status()
            .unwrap();
        assert!(result.success());
    }
}

#[test]
fn time_oracle() {
    in_zone("time_oracle", "UTC", || check("time"));
}

#[test]
fn berlin_zone() {
    in_zone("berlin_zone", "Europe/Berlin", || {
        assert_eq!(
            time::parse(time::RFC822, "01 Jul 21 17:54 CEST").unwrap(),
            "2021-07-01T17:54:00Z"
        );
        for (value, name) in [
            ("2021-07-01T17:54:00+02:00", "CEST"),
            ("2021-07-01T17:54:00+00:00", "+0000"),
            ("2021-07-01T17:54:00Z", "UTC"),
        ] {
            assert_eq!(time::format_string("MST", value).unwrap(), name);
        }
    });
}

#[test]
fn time_parse_oracle() {
    check("time_parse");
}

#[test]
fn template_oracle() {
    check("template");
}

#[test]
fn tabwriter_oracle() {
    check("tabwriter");
}
