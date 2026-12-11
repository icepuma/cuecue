//! Decode/encode throughput per format.
#![allow(clippy::unwrap_used, clippy::pedantic)]

use cuecue_encoding::{FileId, json, toml, yaml};
use divan::{Bencher, counter::BytesCount};

fn main() {
    divan::main();
}

fn json_input() -> String {
    let mut s = String::from("[");
    for i in 0..5_000 {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            r#"{{"id": {i}, "name": "item {i}", "tags": ["a", "b\n"], "price": {i}.25, "ok": true, "n": null}}"#
        ));
    }
    s.push(']');
    s
}

#[divan::bench]
fn json_decode(b: Bencher) {
    let src = json_input();
    b.counter(BytesCount::new(src.len()))
        .bench(|| json::decode(divan::black_box(&src), FileId(0)).map(|d| d.len()));
}

#[divan::bench]
fn json_encode(b: Bencher) {
    let src = json_input();
    let d = json::decode(&src, FileId(0)).unwrap();
    b.counter(BytesCount::new(src.len()))
        .bench(|| json::encode(divan::black_box(d.root().unwrap()), "    ", false));
}

fn yaml_input() -> String {
    let src = json_input();
    let d = json::decode(&src, FileId(0)).unwrap();
    yaml::encode(d.root().unwrap(), true)
}

fn toml_input() -> String {
    let src = format!(r#"{{"items": {}}}"#, json_input());
    let d = json::decode(&src, FileId(0)).unwrap();
    toml::encode(d.root().unwrap()).unwrap()
}

#[divan::bench]
fn yaml_decode(b: Bencher) {
    let src = yaml_input();
    b.counter(BytesCount::new(src.len()))
        .bench(|| yaml::decode(divan::black_box(&src), FileId(0)).map(|d| d.len()));
}

#[divan::bench]
fn yaml_encode(b: Bencher) {
    let src = yaml_input();
    let d = yaml::decode(&src, FileId(0)).unwrap();
    b.counter(BytesCount::new(src.len()))
        .bench(|| yaml::encode(divan::black_box(d.root().unwrap()), true));
}

#[divan::bench]
fn toml_decode(b: Bencher) {
    let src = toml_input();
    b.counter(BytesCount::new(src.len()))
        .bench(|| toml::decode(divan::black_box(&src), FileId(0)).map(|d| d.len()));
}

#[divan::bench]
fn toml_encode(b: Bencher) {
    let src = toml_input();
    let d = toml::decode(&src, FileId(0)).unwrap();
    b.counter(BytesCount::new(src.len()))
        .bench(|| toml::encode(divan::black_box(d.root().unwrap())).unwrap());
}
