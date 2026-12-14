//! Compare the YAML builtins with Go CUE, including error positions.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;
use std::process::Output;
use stdin::run_with_experiment;

fn export(bin: &str, call: &str, experiment: &str) -> io::Result<Output> {
    run_with_experiment(
        bin,
        &["export", "-"],
        &format!("import \"encoding/yaml\"\nx: yaml.{call}\n"),
        experiment,
    )
}

fn compare(call: &str, valid: bool, experiment: &str) -> io::Result<()> {
    let go = export("cue", call, experiment)?;
    assert_eq!(go.status.success(), valid, "{call}: {go:?}");
    let rust = export(env!("CARGO_BIN_EXE_cuecue"), call, experiment)?;
    assert_eq!(rust, go, "{experiment} {call}");
    Ok(())
}

#[test]
fn yaml_marshal_preserves_literals_and_tags() -> io::Result<()> {
    for experiment in ["yamlgoccy", "yamlgoccy=false"] {
        for call in [
            r#"Marshal({v: 1 @yaml(,tag="!T")})"#,
            r#"Marshal({@yaml(,tag="!Root")
                x: {v: 1 @yaml(,tag="!T")} @yaml(,tag="!Map")})"#,
            r#"Marshal(["a\nb", 0x11, 1e2, -0x11, 1_000, 0b11, 1Mi])"#,
            r#"Marshal({v: 0x11, s: "a\nb", a: *[0x11] | [2]})"#,
            "Marshal(0x11)",
            "Marshal(+0x11)",
            "Marshal(0x11 & int)",
            "Marshal(*0x11 | 0x12)",
            "Marshal(source.n)\nsource: {n: 0x11}",
            "Marshal(source)\nsource: 0x11 + 0",
            r#"Marshal(source)
source: "a\nb""#,
            r#"Marshal("a\nb")"#,
            r#"MarshalStream([0x11,1e2,"a\nb"])"#,
            r#"MarshalStream([[0x11,1e2],{v: 2 @yaml(,tag="!T")}])"#,
            "MarshalStream([])",
        ] {
            compare(call, true, experiment)?;
        }
    }
    Ok(())
}

#[test]
fn yaml_marshal_reports_tag_and_value_errors() -> io::Result<()> {
    for experiment in ["yamlgoccy", "yamlgoccy=false"] {
        for call in [
            r#"Marshal({v: 1 @yaml(,tag="bad")})"#,
            r#"MarshalStream([{a: 1}, {v: 1 @yaml(,tag="bad")}])"#,
        ] {
            compare(call, experiment == "yamlgoccy=false", experiment)?;
        }
        for call in [
            r#"Marshal({v: 1 @yaml(,tag="!T") @yaml(,tag="!S")})"#,
            r#"MarshalStream([{v: 1 @yaml(,tag="!T") @yaml(,tag="!S")}])"#,
            "Marshal({a: int})",
            "Marshal({a: len})",
        ] {
            compare(call, false, experiment)?;
        }
    }
    Ok(())
}

#[test]
fn yaml_marshal_uses_the_selected_scalar_source() -> io::Result<()> {
    for experiment in ["yamlgoccy", "yamlgoccy=false"] {
        for call in [
            "Marshal(0x11 | 0x11)",
            "Marshal(+(0x11 | *0x12))",
            "Marshal(a)\na: +(0x11 | *0x12)",
            "Marshal((+(0x11 | *0x12)) & int)",
            "Marshal((0x11 & string) | 17)",
            "Marshal((17 & 18) | 0x11)",
            "Marshal((1 + 16) | 0x11)",
            "Marshal((0x11 | 0x12) & >17)",
            "Marshal((*0x11 | 0x12) & >17)",
            "Marshal((0x11 | 0x12) & 17)",
            "Marshal(close(0x11))",
            "Marshal(a)\na: 0x11 | *17",
            "Marshal(a)\na: 17 | *0x11",
            r#"Marshal(yaml.Unmarshal("0x11"))"#,
            r#"Marshal(yaml.Unmarshal("[0x11,1e2,-0x11]"))"#,
            r#"MarshalStream(yaml.Unmarshal("[0x11,1e2]"))"#,
            r#"Marshal(yaml.UnmarshalStream("0x11\n---\n1e2"))"#,
            r#"MarshalStream(yaml.UnmarshalStream("0x11\n---\n1e2"))"#,
            r#"Marshal([yaml.Unmarshal("0x11")])"#,
            r#"Marshal(yaml.Unmarshal("a: [0x11,1e2]"))"#,
            r#"Marshal(yaml.Unmarshal("a: 0x11").a)"#,
            r#"Marshal(a)
a: yaml.Unmarshal("0x11")"#,
        ] {
            compare(call, true, experiment)?;
        }
    }
    Ok(())
}
