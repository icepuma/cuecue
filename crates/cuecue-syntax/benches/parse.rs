//! Throughput of lexing and parsing the upstream corpus, concatenated into one large input.
//!
//! The corpus is ~1.2 MB: all `.cue` sections of `tests/data/upstream.txtar` that `cue`
//! accepts, each wrapped as `_cN: {...}` so they form one valid file.

use cuecue_syntax::{
    FileId, ParseOptions, lexer::Scanner, lexer::TokenKind, parse_file, parse_file_with,
};
use divan::{Bencher, black_box, counter::BytesCount};
use std::fmt::Write;

fn corpus() -> String {
    let data = include_str!("../tests/data/upstream.txtar");
    let mut out = String::new();
    for (i, case) in data.split("\n-- ").skip(1).enumerate() {
        let Some((header, body)) = case.split_once(" --\n") else {
            continue;
        };
        // Only valid files without a file-level preamble can be nested in a struct.
        if !header.starts_with("ok ")
            || body.contains("package ")
            || body.contains("import")
            || body.contains("@experiment")
            || body.contains("@version")
            || !parse_file(&format!("_c: {{\n{body}\n}}\n"), FileId(0))
                .diagnostics
                .is_empty()
        {
            continue;
        }
        let _ = write!(out, "_c{i}: {{\n{body}\n}}\n");
    }
    assert_eq!(
        parse_file(&out, FileId(0)).diagnostics,
        [] as [cuecue_syntax::Diagnostic; 0]
    );
    out
}

fn main() {
    divan::main();
}

#[divan::bench]
fn lex(b: Bencher) {
    let src = corpus();
    b.counter(BytesCount::of_str(&src)).bench(|| {
        let mut s = Scanner::new(black_box(&src), FileId(0));
        let mut n = 0usize;
        loop {
            let t = s.scan();
            n += 1;
            // Interpolations need the parser's help; the scanner stops sensibly anyway.
            if t.kind == TokenKind::Eof {
                break n;
            }
        }
    });
}

#[divan::bench]
fn parse(b: Bencher) {
    let src = corpus();
    b.counter(BytesCount::of_str(&src))
        .bench(|| parse_file(black_box(&src), FileId(0)));
}

/// Parsing with Go-style comment attachment to every node, as the formatter does.
#[divan::bench]
fn parse_node_comments(b: Bencher) {
    let src = corpus();
    let opts = ParseOptions::default().with_node_comments();
    b.counter(BytesCount::of_str(&src))
        .bench(|| parse_file_with(black_box(&src), FileId(0), &opts));
}
