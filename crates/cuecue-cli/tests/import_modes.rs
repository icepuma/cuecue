//! Compare mode selection, file filters and decoder overrides with Go CUE.
use std::fs;
use std::io::{self, Write as _};
use std::process::{Command, Stdio};

#[test]
fn import_modes() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-import-{}", std::process::id()));
    fs::create_dir(&dir)?;
    for (name, src) in [
        ("v.json", "{\"type\":\"string\"}\n"),
        ("v.yaml", "q: 7\n"),
        ("sample.txt", "a\nsecond line\n"),
        ("extra.custom", "{\"a\":2}"),
        ("schema.cue", "a: int\n"),
        (
            "s.json",
            r#"{"$schema":"http://json-schema.org/draft-07/schema#", "type":"string"}"#,
        ),
    ] {
        fs::write(dir.join(name), src)?;
    }
    let check = |args: &[&str], stdin: &str, valid: bool| -> io::Result<()> {
        let run = |bin: &str| {
            let mut child = Command::new(bin)
                .current_dir(&dir)
                .args(["import", "-o", "-"])
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            if let Some(mut pipe) = child.stdin.take() {
                pipe.write_all(stdin.as_bytes())?;
            }
            child.wait_with_output()
        };
        let go = run("cue")?;
        let rust = run(env!("CARGO_BIN_EXE_cuecue"))?;
        assert_eq!(go.status.success(), valid, "{args:?} {go:?}");
        assert_eq!(rust, go, "{args:?} {stdin:?}");
        Ok(())
    };
    for mode in [
        "jsonschema",
        "openapi",
        "auto",
        "text",
        "data",
        "json",
        "yaml",
        "toml",
    ] {
        check(&[mode, "-"], "{\"type\":\"string\"}\n", true)?;
        check(&[mode, "v.json"], "", true)?;
        check(&[mode, "."], "", true)?;
    }
    for args in [
        &["text"][..],
        &["--name", "txt", "."],
        &["text", "--name", "yaml", "."],
        &["json", "v.yaml"],
        &["json", "--ext", "custom", "."],
        &["text", "--ext", "custom", "."],
        &["jsonschema", "--ext", "json", "v.json"],
        &["json", "--ext", "json", "s.json"],
        &["json:", "s.json"],
        &["text", "--list", "sample.txt"],
        &["text", "-l", "\"sample\"", "sample.txt"],
        &[
            "text",
            "--with-context",
            "-l",
            "path.Ext(filename)",
            "sample.txt",
        ],
        &["schema.cue"],
        &["schema.cue", "v.json"],
        &["s.json", "v.json"],
    ] {
        check(args, "", true)?;
    }
    check(&["cue:", "-"], "", true)?;
    check(&["cue:", "-"], "a: int\n", true)?;
    check(&["text:", "-"], "hello\nworld\n", true)?;
    check(&["text:", "-", "-l", "\"item\""], "value", true)?;
    for args in [
        &["xyz", "-"][..],
        &["jsonl", "v.json"],
        &["binary", "."],
        &["data", "--ext", "json", "v.json"],
        &["openapi", "--ext", "json", "v.json"],
        &["json", "--ext", "custom", "v.yaml"],
        &["--name", "json", "v.json"],
    ] {
        check(args, "", false)?;
    }
    fs::rename(dir.join("s.json"), dir.join("z.json"))?;
    check(&["data", "."], "", true)?;
    check(&["text", "--files", "sample.txt"], "", false)?;
    check(&["text", "--with-context", "sample.txt"], "", false)?;
    check(&["text", "--files", "-l", "\"x\"", "sample.txt"], "", true)?;
    check(&["text", "--files", "--list", "sample.txt"], "", true)?;
    check(&["json:", "-", "--files"], "[1]", false)?;
    fs::write(dir.join("invalid.cue"), "a: missing\n")?;
    check(&["invalid.cue", "v.json"], "", false)?;
    fs::remove_dir_all(dir)
}

#[test]
fn protobuf_diagnostics_use_the_source_path_and_token_column() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-proto-errors-{}", std::process::id()));
    fs::create_dir(&dir)?;
    for src in [
        r#"{"x":1}"#,
        "syntax = \"proto3\";\n/* μ */  unexpected",
        "/* comment\n  */ !",
        "message M {\n",
        "message M { string a; }",
        "message M { @ }",
        "enum E { ! }",
        "message M { map<string, > bad = 1; }",
        "message M { map<string,>bad = 1; }",
        "message M { string a = -1; }",
        "enum E { A=; }",
        "syntax = foo;",
        "import public ;",
        "  /*",
        "syntax = \"abc\\",
    ] {
        fs::write(dir.join("input.json"), src)?;
        let run = |bin: &str| {
            Command::new(bin)
                .current_dir(&dir)
                .env("CUE_REGISTRY", "none")
                .args(["export", "proto+proto:", "input.json"])
                .output()
        };
        let go = run("cue")?;
        assert!(!go.status.success(), "{src:?}");
        assert_eq!(run(env!("CARGO_BIN_EXE_cuecue"))?, go, "{src:?}");
    }
    fs::remove_dir_all(dir)
}
