//! Decode/encode throughput per format.
#![allow(clippy::unwrap_used, clippy::pedantic)]

use cuecue_encoding::{FileId, json};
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
