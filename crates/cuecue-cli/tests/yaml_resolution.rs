//! Compare YAML merge precedence, scalar types and errors with the selected CUE codec.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;
use std::process::Output;
use stdin::run_with_experiment;

fn decode(bin: &str, input: &str, experiment: &str) -> io::Result<Output> {
    run_with_experiment(bin, &["export", "yaml:", "-"], input, experiment)
}

fn compare(input: &str, preview: bool, legacy: bool) -> io::Result<()> {
    for (experiment, valid) in [("yamlgoccy", preview), ("yamlgoccy=false", legacy)] {
        let go = decode("cue", input, experiment)?;
        assert_eq!(go.status.success(), valid, "{experiment} {input}: {go:?}");
        assert_eq!(
            decode(env!("CARGO_BIN_EXE_cuecue"), input, experiment)?,
            go,
            "{experiment} {input}"
        );
    }
    Ok(())
}

#[test]
fn own_keys_before_after_and_between_merges() -> io::Result<()> {
    for input in [
        include_str!("../../cuecue-encoding/tests/data/decode/y_merge_before.yaml"),
        "a: &a {x: 1, y: 1}\nb: &b {x: 2, y: 2, z: 2}\nc:\n  x: 3\n  <<: [*a, *b]\n  z: 3\n",
        "a: &a {x: 1}\nb: &b {x: 2}\nc:\n  <<: *a\n  x: 3\n  <<: *b\n",
        "x: 10\n<<: {<<: {x: 1}, y: 2}\n",
    ] {
        compare(input, true, true)?;
    }
    // The preview decoder drops a shadowed value before checking its type.
    compare("x: 10\n<<: {x: !!int invalid}\n", true, false)
}

#[test]
fn numeric_values_and_mapping_keys() -> io::Result<()> {
    compare(
        include_str!("../../cuecue-encoding/tests/data/decode/y_floats.yaml"),
        true,
        true,
    )?;
    compare(
        "a: [1.2e1000, -1e400, 0X11, 0O17, 0B11, 0o17, 0b11, 08, 077, 1Gi, 0xfffffffffffffffffff, 18446744073709551616]\n",
        true,
        false,
    )?;
    compare(
        "a: !!int 1Gi\nb: !!int 1.5K\nc: !!float 1K\nd: !!float 1.5K\n",
        true,
        true,
    )?;
    compare("-1e3: a\n1_: b\n0__1: c\n+.Inf: d\n0O17: e\n", true, false)
}

#[test]
fn invalid_labels_signs_and_separators() -> io::Result<()> {
    for input in [
        "-0123: a\n",
        "-.Inf: a\n",
        "!!float 1: a\n",
        "a: 1__0e2\n",
        "a: 0_xff\n",
        "a: !!int 1__0x\n",
    ] {
        compare(input, false, false)?;
    }
    compare("a: ++1.2\n", false, true)?;
    compare("a: +-1\n", false, true)
}
