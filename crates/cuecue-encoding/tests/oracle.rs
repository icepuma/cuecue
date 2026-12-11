//! Differential tests against `cue` v0.18.0 outputs recorded by `tests/oracle.sh`.
//!
//! Every case must agree unless it is listed in `tests/data/known-failures.txt` (a ratchet: a
//! listed case that starts agreeing fails too, so the list only shrinks).

#![allow(clippy::unwrap_used, clippy::panic, clippy::pedantic, unreachable_pub)]

#[path = "oracle/export.rs"]
mod export;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cuecue_encoding::{Data, Error, FileId, Location, json, line_col, yaml};

fn decode<'a>(ext: &str, src: &'a str) -> Result<Data<'a>, Error> {
    match ext {
        "json" => json::decode(src, FileId(0)),
        "jsonl" => json::decode_stream(src, FileId(0)),
        "yaml" | "yml" => yaml::decode_stream(src, FileId(0)),
        _ => unreachable!("no decoder for .{ext}"),
    }
}

/// `cue`'s rendering of a decode error.
fn render(e: &Error, name: &str, src: &str) -> String {
    let mut s = e.cue_message(name);
    if let (Location::Span, Some(span)) = (e.location, e.span) {
        let src = src.strip_prefix('\u{feff}').unwrap_or(src);
        let lc = line_col(src, span);
        s.push_str(&format!(":\n    ./{name}:{}:{}", lc.line, lc.col));
    }
    s
}

/// Our output in the oracle's format, or `Err(phrase)` for an evaluation error, which agrees
/// if `cue` failed with a message containing the phrase.
fn ours_decode(path: &Path) -> Result<String, String> {
    let name = path.file_name().unwrap().to_str().unwrap();
    let ext = path.extension().unwrap().to_str().unwrap();
    let src = fs::read_to_string(path).unwrap();
    let data = match decode(ext, &src) {
        Ok(d) => d,
        Err(e) => return Ok(format!("exit 1\n{}\n", render(&e, name, &src))),
    };
    if data.documents().len() == 0 {
        return Ok("exit 0\n\n".into());
    }
    let v = export::from_data(&data)?;
    let d = export::to_data(&v);
    Ok(format!(
        "exit 0\n{}\n",
        json::encode(d.root().unwrap(), "    ", false)
    ))
}

fn agrees(ours: Result<String, String>, want: &str) -> bool {
    match ours {
        Ok(s) => s == want,
        Err(phrase) => want.starts_with("exit 1\n") && want.contains(&phrase),
    }
}

#[test]
fn decode_against_oracle() {
    // The stand-in exporter recurses; deep-nesting cases need room.
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(decode_cases)
        .unwrap()
        .join()
        .unwrap();
}

fn decode_cases() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let known = fs::read_to_string(dir.join("known-failures.txt")).unwrap_or_default();
    let known: Vec<&str> = known
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let mut stats: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut bad = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(dir.join("decode"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e != "out"))
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        let ext = path.extension().unwrap().to_str().unwrap().to_string();
        let want = fs::read_to_string(format!("{}.out", path.display())).unwrap();
        let ours = ours_decode(&path);
        let ok = agrees(ours.clone(), &want);
        let s = stats.entry(ext).or_default();
        s.1 += 1;
        if ok {
            s.0 += 1;
        }
        let listed = known.contains(&name.as_str());
        if ok == listed {
            bad.push(format!(
                "{name}: {}\n--- want\n{want}--- ours\n{}",
                if listed {
                    "listed as known failure but agrees"
                } else {
                    "disagrees"
                },
                match ours {
                    Ok(s) => s,
                    Err(p) => format!("evaluation error containing {p:?}\n"),
                }
            ));
        }
    }
    for (ext, (ok, n)) in &stats {
        eprintln!("decode .{ext}: {ok}/{n} agree with cue");
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
