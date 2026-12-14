//! Scalar scanner behavior for both YAML codecs.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;
use stdin::run_with_experiment;

fn compare(cases: &[(&str, bool, bool)]) -> io::Result<()> {
    for &(input, preview, legacy) in cases {
        for (experiment, valid) in [("yamlgoccy", preview), ("yamlgoccy=false", legacy)] {
            let run =
                |bin: &str| run_with_experiment(bin, &["export", "yaml:", "-"], input, experiment);
            let go = run("cue")?;
            assert_eq!(go.status.success(), valid, "{experiment} {input:?}: {go:?}");
            assert_eq!(
                run(env!("CARGO_BIN_EXE_cuecue"))?,
                go,
                "{experiment} {input:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn block_scalar_options() -> io::Result<()> {
    compare(&[
        ("a: |0\n  x\n", false, false),
        ("a: |00\n  x\n", true, false),
        ("a: |-0\n  x\n", false, false),
        ("a: |0+\n  x\n", false, false),
        ("a: |12\n  x\n", false, false),
        ("a: |-+\n  x\n", true, false),
        ("a: |--\n  x\n", true, false),
        ("a: |--4\n  x\n", true, false),
        ("a: |2-\n  x\n", true, true),
        ("a: |02\n  x\n", true, false),
        ("a: |#comment\n  x\n", false, true),
        ("a: | #comment\n  x\n", true, true),
        ("a: | - A\n  x\n", false, false),
        ("a: |{}\n  x\n", false, false),
        ("a: |!!int x\n  x\n", false, false),
        ("a: |q #comment\n  x\n", false, false),
        ("a: |q\t#comment\n  x\n", false, false),
        ("a: | 2\n  x\n", false, false),
        ("a: |2#comment\n  x\n", true, true),
        ("a: |é\n  x\n", false, false),
        ("|bo: True", false, false),
        ("|foo:f ''", false, false),
        ("|0", true, false),
        (">octal_\nyaml116: 02472256", false, false),
        ("a: >{}\nb: hello\n", false, false),
        ("|r\n  foo  bar\n", false, false),
        ("a: |!!int x\n---\n!b: [\n", false, false),
        ("a: |bad \t# comment\r\n", false, false),
        ("a: >+\n  hello\n  world\n", true, true),
        ("a: |2- # comment\n  hi\n", true, true),
        ("a: |0 # comment\n  text\n", false, false),
        ("a: >-\n  test\n", true, true),
    ])
}

#[test]
fn quoted_escape_sequences() -> io::Result<()> {
    compare(&[
        ("a: \"\\q\"\n", false, false),
        ("a: \"\\-\"\n", false, false),
        ("a: \"\\é\"\n", false, false),
        ("a: \"\\'\"\n", false, true),
        ("a: \"\\/\"\n", true, false),
        ("a: \"\\u\"\n", false, false),
        ("a: \"\\U\"\n", false, false),
        ("a: \"\\x\"\n", false, false),
        ("a: \"\\u12\"\n", false, false),
        ("a: \"\\uD800\"\n", false, false),
        ("a: \"\\uD800\\uDFFF\"\n", true, false),
        ("a: \"\\uD800\\u0041\"\n", false, false),
        ("a: \"\\uD800123456\"\n", false, false),
        ("a: \"\\uDFFF\"\n", true, false),
        ("a: \"\\U00110000\"\n", true, false),
        ("a: \"\\xgg\"\n", true, false),
        ("a: \"\\u00ąa\"\n", true, false),
        ("a: \"foo\\", false, false),
        ("a: \"b\n  \\q\"\n", false, false),
        ("\"\\---", false, false),
        ("a: \"a\n  \\uD800\\u0030\"\n", false, false),
        ("k: \"\\uD83C\\uDF0D\"\n", true, false),
        ("a: \"\\x41\\u20ac\\U0001f600\"\n", true, true),
        ("a: \"\\x\"", true, false),
        ("a: \"\\x", false, false),
        ("a: \"\\u12\"", false, false),
    ])
}

#[test]
fn quoted_line_breaks() -> io::Result<()> {
    compare(&[
        ("a: \"foo", false, false),
        ("a: 'foo", false, false),
        ("a: '\n---\n'\n", false, false),
        ("\"abc\n...\n\"", false, false),
        ("a: \"a\n\tb\"", false, true),
        ("a: 'a\n\tb'", false, true),
        ("a: \"a\n  \tb\"", true, true),
        ("\"a\n\tb\"", true, true),
        ("a: \"a\\\n---\n\"", true, false),
        ("a: \"a\n---b\"", true, true),
        ("a: \"a\n\n b\"", true, true),
        ("a: \"a\\\n\n b\"", true, true),
        ("a: \"a\r\nb\"", true, true),
        ("a: \"a\t\n b\"", true, true),
        ("a: \"a\\t\n  b\"", true, true),
        ("a: 'a\t\n b'", true, true),
        ("a: \"a\u{85}b\"", true, true),
        ("a: \"a\u{2028}b\"", true, true),
        ("a: \"a\n---", false, false),
        ("a: '\n...\n'\n", false, false),
        ("\"a\n\n---\n\"", false, false),
        ("a: \"a\\\n  \tb\"", true, true),
        ("a: \"a\r\n---\r\n\"", false, false),
    ])
}

#[test]
fn stream_document_conflict_positions() -> io::Result<()> {
    for input in [
        "---\n---\n---\na: b\n",
        "---\n---\n---\n---\n2\n",
        "null\n---\nnull\n---\ntrue\n",
        "1\n---\n1\n---\n2\n",
        "1\n---\n1\n---\ntrue\n",
        "[1]\n---\n[1]\n---\n[2]\n",
        "[1]\n---\n[1]\n---\n[true]\n",
        "- a: 1\n---\n- a: true\n",
        "a: 1\n---\na: 1\n---\na: true\n",
        "{a: 1}\n---\n{a: 1}\n---\n{a: true}\n",
        "{a: 1}\n---\na: true\n",
        "a: 1\n---\n{a: true}\n",
        "{a: {b: 1}}\n---\n{a: {b: true}}\n",
        "a: {b: 1}\n---\na: {b: true}\n",
        "&x {a: 1}\n---\n&y {a: true}\n",
        "&x\na: 1\n---\n&y\na: true\n",
        "&x\n  a: 1\n---\n&y\n  a: true\n",
        "!!map {a: 1}\n---\n!!map {a: true}\n",
        "!!map\na: 1\n---\n!!map\na: true\n",
        "&x [1]\n---\n&y [true]\n",
        "!!seq [1]\n---\n!!seq [true]\n",
    ] {
        compare(&[(input, false, false)])?;
    }
    compare(&[
        ("[1]\n---\n[1]\n---\n[1]\n", true, true),
        ("a: 1\n---\na: 1\n---\na: 1\n", true, true),
    ])
}

#[test]
fn stream_and_source_embedding_positions() -> io::Result<()> {
    for (format, input) in [
        ("jsonl:", "1\n1\ntrue\n"),
        ("jsonl:", "[1]\n[2]\n"),
        ("jsonl:", "{\"a\":1}\n{\"a\":true}\n"),
        ("cue:", "1\n1\ntrue\n"),
        ("cue:", "[1]\n[2]\n"),
        ("cue:", "{a:1}\n{a:true}\n"),
    ] {
        let run =
            |bin: &str| run_with_experiment(bin, &["export", format, "-"], input, "yamlgoccy");
        let go = run("cue")?;
        assert!(!go.status.success(), "{format} {input:?}: {go:?}");
        assert_eq!(run(env!("CARGO_BIN_EXE_cuecue"))?, go, "{format} {input:?}");
    }
    Ok(())
}
