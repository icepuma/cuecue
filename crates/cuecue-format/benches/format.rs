//! Formatting throughput over every input of `tests/data/fmt.txtar` that `cue fmt` accepts.

use cuecue_format::{FormatOptions, format, format_source};
use cuecue_syntax::{Ast, FileId, ParseOptions, parse_file_with};
use divan::{Bencher, black_box, counter::BytesCount};

fn inputs() -> Vec<&'static str> {
    let data = include_str!("../tests/data/fmt.txtar");
    let mut out = Vec::new();
    let mut parts = data.split("\n-- ").skip(1).peekable();
    while let Some(sec) = parts.next() {
        let Some((header, body)) = sec.split_once(" --\n") else {
            continue;
        };
        let accepted = parts.peek().is_some_and(|n| n.starts_with("out "));
        if header.starts_with("in ") && accepted {
            out.push(body);
        }
    }
    out
}

fn main() {
    divan::main();
}

/// Format only, from an existing `cuecue-syntax` parse.
#[divan::bench]
fn format_corpus(b: Bencher) {
    let srcs = inputs();
    let popts = ParseOptions::default().with_node_comments();
    let asts: Vec<Ast> = srcs
        .iter()
        .map(|s| parse_file_with(s, FileId(0), &popts).ast)
        .collect();
    let bytes: usize = srcs.iter().map(|s| s.len()).sum();
    let opts = FormatOptions::default();
    b.counter(BytesCount::new(bytes)).bench(|| {
        for (ast, src) in asts.iter().zip(&srcs) {
            let _ = black_box(format(ast, black_box(src), &opts));
        }
    });
}

/// Parse with `cuecue-syntax`, then format.
#[divan::bench]
fn parse_and_format_corpus(b: Bencher) {
    let srcs = inputs();
    let bytes: usize = srcs.iter().map(|s| s.len()).sum();
    let opts = FormatOptions::default();
    b.counter(BytesCount::new(bytes)).bench(|| {
        for src in &srcs {
            let _ = black_box(format_source(black_box(src), &opts));
        }
    });
}

/// A large generated file shaped like `cuecue eval` output: 30,000 small structs (~3.3 MB).
fn large_input() -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for i in 0..30_000 {
        let _ = write!(
            s,
            "item{i}: {{\n\tname: \"item-{i}\"\n\tid:   {i}\n\ttags: [\"a\", \"b\", \"c\"]\n\tmeta: {{\n\t\tenabled: true\n\t\tratio:   0.5\n\t}}\n}}\n"
        );
    }
    s
}

/// Parse and format one large file.
#[divan::bench(sample_count = 10)]
fn format_large(b: Bencher) {
    let src = large_input();
    let opts = FormatOptions::default();
    b.counter(BytesCount::of_str(&src))
        .bench(|| format_source(black_box(&src), &opts));
}
