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

#[test]
fn merge_indicator_as_key_or_value() -> io::Result<()> {
    compare("a: &x <<\nb: [<<, *x]\nc: {y: <<}\n", true, false)?;
    compare("x: &x {a: 1}\ny:\n  !!merge \"<<\": *x\n", true, true)?;
    compare("x: !!merge anything\n", false, false)?;
    compare("x: !!merge <<\n", false, false)
}

#[test]
fn tags_at_end_of_input() -> io::Result<()> {
    for input in [
        include_str!("../../cuecue-encoding/tests/data/decode/mut_056.yaml"),
        "v: !foo",
        "v: !!unknown",
    ] {
        compare(input, true, false)?;
    }
    compare("v: !!str", true, true)?;
    compare("v: !!unknown\n", false, false)
}

#[test]
fn secondary_tags_on_mappings_and_scalars() -> io::Result<()> {
    for input in [
        include_str!("../../cuecue-encoding/tests/data/decode/mut_116.yaml"),
        "!!unknown True: a\n",
        "!!map 077: x\n",
        "!!set <<: {x: 1}\n",
        "!!foo <<: {x: 1}\n",
        "x: !!map\n",
        "x: !!seq\n",
    ] {
        compare(input, true, false)?;
    }
    for input in [
        "!!seq x: a\n",
        "!!omap x: a\n",
        "x: !!map 1\n",
        "x: !!seq 1\n",
        "x: !!set 1\n",
        "x: !!omap 1\n",
        "x: !!foo 1\n",
        "x: 1\n!!unknown key: 2\n",
        "{!!unknown key: 2}\n",
        "x: !!unknown\n",
    ] {
        compare(input, false, false)?;
    }
    Ok(())
}

#[test]
fn tagged_numbers_and_error_positions() -> io::Result<()> {
    for input in [
        "v: !!float \".Inf\"\n",
        "v: !!float \".NaN\"\n",
        "v: !!float +.inf\n",
        "v: !!float .Inf\n",
        "v: !!float .NaN\n",
        "a: &x .inf\n",
        "v: !!float 1e999999999\n",
        "v: &x !!float .inf\n",
        "v: !!float &x .inf\n",
        "v: !!float\n   .inf\n",
        "v: !!float\n   notnum\n",
        "v: !!float\n   1e999999999\n",
    ] {
        compare(input, false, false)?;
    }
    Ok(())
}

#[test]
fn incompatible_collection_tags() -> io::Result<()> {
    for input in [
        "v: !!str []\n",
        "v: !!str\n  a: b\n",
        "v: !!set []\n",
        "v: !!omap {}\n",
    ] {
        compare(input, false, true)?;
    }
    Ok(())
}

#[test]
fn primary_tag_handles_and_verbatim_tags() -> io::Result<()> {
    for input in [
        include_str!("../../cuecue-encoding/tests/data/decode/cuesrc_160.yaml"),
        "%TAG ! tag:yaml.org,2002:\n---\nv: !int \"123\"\n",
        "%TAG ! tag:yaml.org,2002:\n---\nv: ! 123\n",
        "!<tag:yaml.org,2002:merge> <<: {x: 2}\n",
    ] {
        compare(input, true, true)?;
    }
    for input in [
        "%TAG ! tag:yaml.org,2002:\n---\nv: !str 123\n---\nv: !str 123\n",
        "v: !str 123\n",
        "v: !<tag:yaml.org,2002:unknown> 123\n",
        "v: !<tag:example.org,2023:something> 123\n",
        "v: !<tag:yaml.org,2002:merge> <<\n",
    ] {
        compare(input, false, false)?;
    }
    compare("v: !<tag:yaml.org,2002:str> 123\n", false, true)?;
    compare("v: !<tag:yaml.org,2002:int> \"123\"\n", false, true)
}

#[test]
fn columns_after_tags_and_unicode() -> io::Result<()> {
    for input in [
        "v: [!!str é, !!int 4, .Inf]\n",
        "v: [!!str 'é', !!float .Inf]\n",
        "v: [!!int 4, .Inf]\n",
        "v: [!!int 4,\n  .Inf]\n",
        "!!str v: .Inf\n",
        "é: .Inf\n",
        "🌐: .Inf\n",
        "a: 1\né: .Inf\n",
    ] {
        compare(input, false, false)?;
    }
    Ok(())
}

#[test]
fn preview_decoder_corpus() -> io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cuecue-encoding/tests/data/decode");
    let mut paths = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.retain(|p| p.extension().is_some_and(|ext| ext == "yaml"));
    paths.sort();
    assert!(paths.len() >= 688, "incomplete YAML corpus");
    let mut failures = Vec::new();
    for path in &paths {
        let input = std::fs::read_to_string(path)?;
        let go = decode("cue", &input, "yamlgoccy")?;
        let rust = decode(env!("CARGO_BIN_EXE_cuecue"), &input, "yamlgoccy")?;
        if go != rust || go.status.code().is_none() {
            let name = path.file_name().expect("YAML file name").to_string_lossy();
            eprintln!("preview difference {name} Go {go:?}, Rust {rust:?}");
            failures.push(name);
        }
    }
    let count = paths.len();
    eprintln!("preview YAML: {}/{count} exact", count - failures.len());
    assert!(failures.is_empty(), "{failures:?}");
    Ok(())
}
