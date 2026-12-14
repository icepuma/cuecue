//! Compare argument parsing, flag errors and standard input diagnostics with Go CUE.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;
use std::process::Output;
use stdin::run_with_experiment;

const RUST: &str = env!("CARGO_BIN_EXE_cuecue");

fn run(bin: &str, args: &[&str]) -> io::Result<Output> {
    run_with_input(bin, args, "a: 1\n")
}

fn run_with_input(bin: &str, args: &[&str], input: &str) -> io::Result<Output> {
    run_with_experiment(bin, args, input, "")
}

#[test]
fn stdin_decode_errors_use_dash_as_filename() -> io::Result<()> {
    for command in ["export", "eval", "def"] {
        for (format, input) in [
            ("yaml:", "v: [1,2"),
            ("yaml:", "v: *foo"),
            ("yaml:", "v: 1\n---\nx: [1,2"),
            ("json:", r#"{"v":1,}"#),
            ("toml:", "v = [1"),
        ] {
            let args = [command, format, "-"];
            let go = run_with_input("cue", &args, input)?;
            assert!(!go.status.success(), "{args:?} {input:?}");
            let rust = run_with_input(RUST, &args, input)?;
            assert_eq!(rust, go, "{args:?} {input:?}");
        }
    }
    Ok(())
}

fn compare_yaml(cases: &[&str]) -> io::Result<()> {
    for &input in cases {
        for experiment in ["yamlgoccy", "yamlgoccy=false"] {
            let args = ["export", "yaml:", "-"];
            let go = run_with_experiment("cue", &args, input, experiment)?;
            let rust = run_with_experiment(RUST, &args, input, experiment)?;
            assert_eq!(rust, go, "{experiment} {input:?}");
        }
    }
    Ok(())
}

#[test]
fn preview_yaml_tag_shapes() -> io::Result<()> {
    compare_yaml(&[
        "x: !!int [1]",
        "x: !!float {a: 1}",
        "x: !!str\n  a: 1",
        "x: !!str\n  - abc",
        "!!set []",
        "x: !!seq {}",
        "!!omap {a: 1}",
        "x: !!seq\n  a: 1",
        "x: !!map\n  - item",
        "x: !!str <<",
        "a: !!merge\n",
        "!x!foo 1",
        "x: !!merge <<",
        "x: !!merge \"<<\"",
        "!!merge bad: {x: 1}",
        "!!merge \"<<\": {x: 1}",
        "x: !!merge {y: 2}",
        "x: !!merge [1]",
    ])
}

#[test]
fn preview_yaml_streams_and_errors() -> io::Result<()> {
    compare_yaml(&[
        "x: {a:1, b:2, nested:{url:http://foo:1/path?x=3, time:12:34:56}}",
        "x: {a:[hi:you], q:a:b, z: b: c}",
        "x: [a:b,c:d]",
        "x: {http://foo: 1}",
        "x: 1\n---\ny: {a:1}",
        "x: >\n  a\n\n  b",
        "x: >-\n  a\n  é",
        "x: >+\n  a\n  b\n",
        "x: >\n  a\n  bc",
        "x: |+\n",
        "x: |-\n  hello   \n",
        "%YAML 1.2\n---\nv: 1",
        "%YAML 1.4\n---\nv: 1",
        "[foo]bar",
        "{[.]}",
        "a: 1\nb 2\nc: 3",
        ": 1",
        "a: &ä 1\nb: *ä",
        "a: &x hi\nv: !!str *x",
        "a: *",
        "a: &",
        "a: *a,b",
        "%TAG !%79! tag:yaml.org,2002:\n---\nv: !%79!int '1'",
        "%FOO bar\n---\na: 1",
        "%FOO bar",
        "a: ,hi",
        "x: }hi",
        "]",
        "[1]: x",
        "{a:\t1,\tb: 2}",
        "x:\ny",
        "- x\ny",
        "a: 1\n- b",
        "[:a]",
        "[a: :b]",
        "v: [,A,",
        "a:\n\tb: 1",
        "[a]\n#abc\nb",
        "[a] #abc\nb",
        "[a]\n\n#def\n\nb",
        "[a]\n#abc\n",
        "[a] #abc\n#def\nb",
        "- \t1",
        "a: b\tc",
        "a: 1\t 2",
        "x: {a:1, b: :foo}",
        "a: [",
        "v:\n- [A,",
        "a\0b",
        "[a: [1, ][",
        "a: [1,",
        "a: [1,2}",
        "a: [\n  1,\n  2\n",
        "a: {",
        "a: {a:1",
        "a: {a: [1,2",
        "a: {a:",
        "a: {a: b,",
        "a: 1\n---\nv: *foo",
        "a: 1\n---\nv: [1",
        "v: &a 1\n---\nw: *a\n",
        "x: 1\n---\n",
        "---\n---\nx: 1",
        "x: |+\n\ny: 1\n",
        "x: >+\n\n\ny: 1\n",
        "a: 1\n   b: 2",
        "x: foo: bar",
        "v: {a: 1\n  b: 2}",
        "v: [1\n  foo: 2]",
        "x: [1,,2]",
        "a: [1,2\nb: 3",
        "a: [1,2\n  b: 3]",
        "a: [1,2\n    b: 3]",
        "a: [1,2\nb]",
        "a: {a:1\n  b:2}",
        "a: {a:1\n      b: 2}",
        "x: 'abc",
        "a: \"xyz",
    ])
}

#[test]
fn command_flags() -> io::Result<()> {
    let mut differences = Vec::new();
    for args in [
        &["eval", "-e", "-1", "-"][..],
        &["help", "--", "experiment"],
        &["help", "--", "modules"],
        &["help", "--", "eval"],
        &["help", "experiment"],
        &["help", "-h", "experiment"],
        &["help", "experiment", "-h"],
        &["lsp", "serve", "-h"],
        &["mod", "rename", "--help"],
        &["mod", "publish", "--help"],
        &["mod", "upgrade", "--help"],
        &["mod", "rename"],
        &["mod", "upgrade", "a", "b"],
        &["eval", "--all=0", "-"],
        &["eval", "--all=1", "-"],
        &["eval", "--help=false", "-"],
        &["eval", "-aa", "-"],
        &["eval", "--out", "cue", "--out", "json", "-"],
        &["eval", "-x", "-h"],
        &["-C", "missing", "eval", "--help"],
        &["eval", "--all=no", "-"],
        &["eval", "--all=TRUE", "-"],
        &["eval", "--help", "--bad"],
        &["eval", "--all=", "-"],
        &["eval", "--all=false", "--all=true", "-"],
        &["eval", "-e", "a", "-e", "2", "-"],
        &["eval", "--", "-"],
        &["eval", "-i", "-i", "-"],
        &["eval", "-h=false", "-"],
        &["eval", "-C", ".", "-"],
        &["eval", "--all=t", "-"],
        &["eval", "-a=1", "-"],
        &["eval", "--out", "-h", "-"],
    ] {
        let go = run("cue", args)?;
        let rust = run(RUST, args)?;
        if rust != go {
            differences.push(format!("cue {args:?}\nGo {go:?}\nRust {rust:?}"));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    Ok(())
}

#[test]
fn version_ignores_extra_arguments() -> io::Result<()> {
    // Each binary reports its own build information. Check that the extra
    // argument leaves the entire output unchanged on each binary.
    let version = |bin: &str| -> io::Result<Output> {
        let plain = run(bin, &["version"])?;
        assert!(plain.status.success(), "{bin}: {plain:?}");
        assert_eq!(run(bin, &["version", "extra"])?, plain, "{bin}");
        Ok(plain)
    };
    let go = version("cue")?;
    let rust = version(RUST)?;
    assert_eq!(rust.status.code(), go.status.code());
    assert_eq!(rust.stderr, go.stderr);
    let language = |result: &Output| {
        String::from_utf8_lossy(&result.stdout)
            .lines()
            .find(|line| line.starts_with("CUE language version "))
            .expect("CUE language version")
            .to_owned()
    };
    assert_eq!(language(&rust), language(&go));
    Ok(())
}

#[test]
fn non_finite_data_numbers_keep_their_literal_kind_and_position() -> io::Result<()> {
    for (args, input) in [
        (["export", "yaml:", "-"].as_slice(), "a: .nan"),
        (&["export", "yaml:", "-"], "a: [.Inf, +.INF, -.inf, .NaN]"),
        (&["export", "yaml:", "-"], "a:\n  b: .nan\nc: -.inf"),
        (&["export", "yaml:", "-"], "a: .nan\n---\nb: .inf"),
        (
            &["export", "--list", "yaml:", "-"],
            "a: -.inf\n---\nb: .nan",
        ),
        (&["export", "-l", "nested", "yaml:", "-"], "a: .inf"),
        (
            &["export", "toml:", "-"],
            "a = [inf, +inf, -inf, nan, +nan, -nan]",
        ),
    ] {
        for experiment in ["yamlgoccy", "yamlgoccy=false"] {
            let go = run_with_experiment("cue", args, input, experiment)?;
            assert!(!go.status.success(), "{args:?} {input:?}");
            let rust = run_with_experiment(RUST, args, input, experiment)?;
            assert_eq!(rust, go, "{experiment} {args:?} {input:?}");
        }
    }
    for (format, input) in [
        ("yaml:", r#"a: [".inf", ".nan", "-.inf"]"#),
        ("cue:", "NaN: 1\nInf: 2\na: [NaN, +Inf, -Inf]"),
    ] {
        let args = ["export", format, "-"];
        let go = run_with_input("cue", &args, input)?;
        assert!(go.status.success(), "{input}: {go:?}");
        assert_eq!(run_with_input(RUST, &args, input)?, go, "{input}");
    }
    Ok(())
}

#[test]
fn non_finite_data_numbers_in_builtins_report_each_decoded_position() -> io::Result<()> {
    for (package, call) in [
        ("yaml", r#"Unmarshal("a: [-.inf, .nan]\nb: +.Inf")"#),
        ("yaml", r#"UnmarshalStream("a: .inf\n---\nb: -.inf")"#),
        ("yaml", r#"Validate("a: .inf\n---\nb: -.inf", {})"#),
        ("yaml", r#"ValidatePartial("a: .nan", {})"#),
        ("toml", r#"Unmarshal("a = [inf, nan, -inf]")"#),
    ] {
        let input = format!("import \"encoding/{package}\"\nx: {package}.{call}");
        let args = ["export", "-"];
        for experiment in ["yamlgoccy", "yamlgoccy=false"] {
            let go = run_with_experiment("cue", &args, &input, experiment)?;
            assert!(!go.status.success(), "{input}");
            let rust = run_with_experiment(RUST, &args, &input, experiment)?;
            assert_eq!(rust, go, "{experiment} {input}");
        }
    }
    Ok(())
}

#[test]
fn list_arithmetic_diagnostics() -> io::Result<()> {
    for input in [
        "a: [1]\ne: a + a",
        "e: [1] + [2]",
        "e: [1] * 2",
        "e: [1] + 2",
    ] {
        let args = ["export", "-"];
        let go = run_with_input("cue", &args, input)?;
        assert!(!go.status.success());
        assert_eq!(run_with_input(RUST, &args, input)?, go, "{input}");
    }
    Ok(())
}

#[test]
fn binary_input_and_output_preserve_arbitrary_bytes() -> io::Result<()> {
    for data in [
        b"".as_slice(),
        b"abc\n",
        b"\xef\xbb\xbf1",
        b"\x00\xffa",
        b"\xfe\xff\x00a",
    ] {
        for args in [
            &["export", "binary:", "-"][..],
            &["eval", "binary:", "-"],
            &["export", "--out", "binary", "binary:", "-"],
        ] {
            let go = run_with_experiment("cue", args, data, "")?;
            assert!(go.status.success(), "{go:?}");
            let rust = run_with_experiment(RUST, args, data, "")?;
            assert_eq!(rust, go, "{args:?} {data:?}");
        }
    }
    Ok(())
}

#[test]
fn list_flag_places_data_once_and_leaves_cue_expressions_separate() -> io::Result<()> {
    for args in [
        &["export", "--list", "-"][..],
        &["export", "--list", "-e", "a", "-e", "b", "-"],
        &["export", "--list", "--out", "yaml", "-"],
        &["export", "--list", "binary:", "-"],
        &["export", "--list", "text:", "-"],
    ] {
        let input = "a: 1\nb: 2\n";
        let go = run_with_input("cue", args, input)?;
        assert!(go.status.success(), "{go:?}");
        assert_eq!(run_with_input(RUST, args, input)?, go, "{args:?}");
    }
    Ok(())
}

#[test]
fn input_forms_report_the_command_mode() -> io::Result<()> {
    for command in ["export", "eval", "vet", "def"] {
        for scope in [
            "json+json+graph:",
            "yaml+schema:",
            "ini+dag:",
            "xml+koala+graph:",
        ] {
            let args = [command, scope, "-"];
            let go = run_with_input("cue", &args, "{}")?;
            assert!(!go.status.success(), "{args:?}");
            assert_eq!(run_with_input(RUST, &args, "{}")?, go, "{args:?}");
        }
    }
    Ok(())
}

#[test]
fn protobuf_stdin_distinguishes_encoding_and_interpretation() -> io::Result<()> {
    for tag in ["pb:", "pb+data:", "pb+schema:", "pb+json:", "binarypb:"] {
        let args = ["export", tag, "-"];
        for input in [b"{}".as_slice(), b"\x00\xff"] {
            let go = run_with_experiment("cue", &args, input, "")?;
            assert_eq!(
                run_with_experiment(RUST, &args, input, "")?,
                go,
                "{tag} {input:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn text_input_honors_the_byte_order_mark() -> io::Result<()> {
    for data in [
        b"\xfe\xff\x001".as_slice(),
        b"\xff\xfe1\x00",
        b"\xef\xbb\xbf1",
        b"\xff",
    ] {
        for tag in ["cue:", "json:", "text:", "yaml:"] {
            let args = ["export", tag, "-"];
            let go = run_with_experiment("cue", &args, data, "")?;
            assert_eq!(
                run_with_experiment(RUST, &args, data, "")?,
                go,
                "{tag} {data:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn repeated_field_documentation() -> io::Result<()> {
    for input in [
        "// A\nx: 1\n//A\nx: int\n// B\nx: 1\n",
        "// A\nx: y: 1\n// A\nx: y: int\n",
        "//\n// Foo  \n//\n//\n// Bar\n//\nx: 1\n// Foo\n//\n// Bar\nx: int\n",
        "// A\na: 1\n// B\nx: a\n// B\nx: int\n",
    ] {
        for args in [&["def", "-"][..], &["def", "-e", "x", "-"]] {
            let go = run_with_input("cue", args, input)?;
            assert!(go.status.success());
            assert_eq!(run_with_input(RUST, args, input)?, go, "{args:?} {input:?}");
        }
    }
    Ok(())
}

#[test]
fn command_specific_flags() -> io::Result<()> {
    for command in ["eval", "export", "def", "vet", "import"] {
        for flag in [
            "--files",
            "--recursive",
            "--inline-imports",
            "--dry-run",
            "--all",
            "--simplify",
            "--show-hidden",
            "--show-optional",
            "--show-attributes",
            "--concrete",
            "--escape",
            "--inject-vars",
            "-c=false",
            "-Rfoo",
            "-ac",
            "-fcs",
            "-H",
            "-A",
            "-T",
            "-a=1",
            "-xyz",
        ] {
            let args = [command, flag, "--help"];
            assert_eq!(run(RUST, &args)?, run("cue", &args)?, "{args:?}");
        }
    }
    Ok(())
}

#[test]
fn output_qualifiers_and_forms() -> io::Result<()> {
    for command in ["eval", "def", "export"] {
        for format in [
            "jsonl",
            "ndjson",
            "cue+compact=foo",
            "json+compact=0",
            "json+indentSequences",
            "json+x",
            "cue+foo=true",
            "json+yaml",
            "data+schema",
            "json+compact+",
            "json+compact=1",
            "json+json",
            "yaml+indentSequences=0",
            "proto",
            "go",
            "pb",
            "graph",
            "schema",
            "auto",
            "cue+data",
            "jsonschema+strict",
            "jsonschema+yaml",
            "jsonschema+cue",
            "json+pb",
            "jsonl+compact",
            "koala",
        ] {
            let args = [command, "--out", format, "-"];
            assert_eq!(run(RUST, &args)?, run("cue", &args)?, "{args:?}");
        }
    }
    Ok(())
}

#[test]
fn qualified_output_files_and_stdout() -> io::Result<()> {
    use std::{fs, process::Command};
    let dir = std::env::temp_dir().join(format!("cuecue-output-{}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::write(dir.join("x.cue"), "a: 1\n")?;
    let capture = |bin: &str, args: &[&str]| -> io::Result<_> {
        let output = Command::new(bin)
            .current_dir(&dir)
            .env("CUE_REGISTRY", "none")
            .args(args)
            .output()?;
        let mut files = std::collections::BTreeMap::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_name() != "x.cue" {
                files.insert(entry.file_name(), fs::read(entry.path())?);
                fs::remove_file(entry.path())?;
            }
        }
        Ok((output, files))
    };
    for command in ["eval", "def", "export"] {
        for name in [
            "test",
            "foo.abc",
            "data.json",
            "a.yaml",
            "out.cue",
            "json:-",
            "cue:-",
            "text:-",
            "bad:-",
            "data:-",
            "schema:-",
            "graph:-",
            "yaml:foo",
            "-",
        ] {
            for format in [&[][..], &["--out", "json"], &["--out", "cue"]] {
                let mut args = vec![command, "-f"];
                args.extend_from_slice(format);
                args.extend(["-o", name, "x.cue"]);
                assert_eq!(capture(RUST, &args)?, capture("cue", &args)?, "{args:?}");
            }
        }
    }
    fs::remove_dir_all(dir)
}
