//! Fuzz-style robustness: every decoder returns `Ok` or `Err` on mutated corpus inputs.

#![allow(clippy::unwrap_used, clippy::panic, clippy::pedantic, unreachable_pub)]

use std::fs;
use std::path::Path;

use cuecue_encoding::{FileId, Kind, NodeRef, json, toml, yaml};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

const SPICE: &[&str] = &[
    "\n", " ", "\t", ":", "- ", "[", "]", "{", "}", ",", "\"", "'", "\\", "#", "&a", "*a", "!!",
    "<<", "---", "...", "|", ">", "?", "%", "\u{e9}", "\u{2028}", "\r", "0x", "1e", "-", ".",
];

fn mutate(rng: &mut Rng, src: &str) -> String {
    let mut s: Vec<char> = src.chars().collect();
    for _ in 0..1 + rng.below(4) {
        let at = rng.below(s.len() + 1);
        match rng.below(3) {
            0 if !s.is_empty() => {
                let end = (at + 1 + rng.below(4)).min(s.len());
                s.drain(at.min(end)..end);
            }
            1 => {
                let ins = SPICE[rng.below(SPICE.len())];
                s.splice(at..at, ins.chars());
            }
            _ => {
                if !s.is_empty() {
                    let i = rng.below(s.len());
                    let c = s[i];
                    s.insert(at, c);
                }
            }
        }
    }
    s.into_iter().collect()
}

fn corpus(exts: &[&str]) -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/decode");
    let mut v: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| exts.iter().any(|x| e == *x)))
        .collect();
    v.sort();
    v.iter().map(|p| fs::read_to_string(p).unwrap()).collect()
}

fn run(exts: &[&str], decode: impl Fn(&str)) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for src in corpus(exts) {
        decode(&src);
        for _ in 0..40 {
            decode(&mutate(&mut rng, &src));
        }
    }
}

#[test]
fn json_never_panics() {
    run(&["json", "jsonl"], |s| {
        if let Ok(d) = json::decode(s, FileId(0)) {
            let _ = toml::encode(d.root().unwrap());
        }
        let _ = json::decode_stream(s, FileId(0));
    });
}

#[test]
fn yaml_never_panics() {
    run(&["yaml"], |s| {
        let _ = yaml::decode_stream(s, FileId(0));
    });
}

#[test]
fn toml_never_panics() {
    run(&["toml"], |s| {
        if let Ok(d) = toml::decode(s, FileId(0)) {
            let _ = toml::encode(d.root().unwrap());
        }
    });
}

#[test]
fn toml_deep_nesting() {
    let ok = format!("a = {}1{}\n", "[".repeat(10_000), "]".repeat(10_000));
    assert!(toml::decode(&ok, FileId(0)).is_ok());
    let deep = format!("a = {}{}\n", "[{x=".repeat(6_000), "1}]".repeat(6_000));
    let e = toml::decode(&deep, FileId(0)).unwrap_err();
    assert!(
        e.message.contains("maximum of 10000 levels"),
        "{}",
        e.message
    );
}

#[test]
fn yaml_deep_nesting() {
    let flow = format!("{}{}", "[".repeat(9_999), "]".repeat(9_999));
    assert!(yaml::decode_stream(&flow, FileId(0)).is_ok());
    let too_deep = format!("{}{}", "[".repeat(10_001), "]".repeat(10_001));
    let e = yaml::decode_stream(&too_deep, FileId(0)).unwrap_err();
    assert_eq!(e.message, "exceeded max depth of 10000");
    let block: String = (0..2_000)
        .map(|i| format!("{}a:\n", " ".repeat(i)))
        .collect();
    assert!(yaml::decode_stream(&block, FileId(0)).is_ok());
}

/// What we write as YAML reads back as the same data.
#[test]
fn yaml_round_trip() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut checked = 0;
    for sub in ["encode", "decode"] {
        let mut paths: Vec<_> = fs::read_dir(root.join(sub))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        paths.sort();
        for p in paths {
            let src = fs::read_to_string(&p).unwrap();
            let Ok(d) = json::decode(&src, FileId(0)) else {
                continue;
            };
            // go-yaml reads floats beyond f64 as strings, so these do not round-trip in cue either.
            if huge_float(d.root().unwrap()) {
                continue;
            }
            let want = json::encode(d.root().unwrap(), "", false);
            let y = yaml::encode(d.root().unwrap(), true);
            let back = yaml::decode_stream(&y, FileId(0))
                .unwrap_or_else(|e| panic!("{}: {e}\n{y}", p.display()));
            let got = json::encode(back.root().unwrap(), "", false);
            assert_eq!(got, want, "{}\n{y}", p.display());
            checked += 1;
        }
    }
    assert!(checked > 20, "{checked}");
}

fn huge_float(n: NodeRef<'_, '_>) -> bool {
    match n.kind() {
        Kind::Float(f) => !f.parse::<f64>().is_ok_and(f64::is_finite),
        Kind::List(_) => n.items().any(huge_float),
        Kind::Map(_) => n.entries().any(|(_, v)| huge_float(v)),
        _ => false,
    }
}
