//! Run each mod edit in the same directory with identical initial files.
//! Verify failed edits as well, including whether either file changed.
use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Output};

const MODULE: &str = r#"module: "example.com/main@v0"
language: version: "v0.17.0"
source: kind: "git"
deps: {
    "example.com/lib@v0": {v: "v0.1.0", default: true}
    "example.com/other@v1": v: "v1.0.0"
}
custom: "example.com": {a:1, longer:{}, x:{}, y:[1, 2], zzz: {}, zzzz: true}
"#;
const LOCAL: &str = r#"deps: {
    "example.com/lib@v0": replaceWith: "../lib"
    "example.com/other@v1": {}
    "example.com/tmp@v1": replaceWith: "./tmp"
}
"#;

#[derive(Debug, PartialEq)]
struct Outcome {
    output: Output,
    module: String,
    local: Option<String>,
}

fn run(dir: &Path, bin: &str, args: &str, local: bool) -> io::Result<Outcome> {
    let module = dir.join("cue.mod/module.cue");
    let overlay = dir.join("cue.mod/local-module.cue");
    fs::write(&module, MODULE)?;
    if local {
        fs::write(&overlay, LOCAL)?;
    } else if overlay.try_exists()? {
        fs::remove_file(&overlay)?;
    }
    let output = Command::new(bin)
        .current_dir(dir)
        .env("CUE_REGISTRY", "none")
        .env("CUE_CACHE_DIR", dir.join(".cache"))
        .args(["mod", "edit"])
        .args(args.split_whitespace())
        .output()?;
    Ok(Outcome {
        output,
        module: fs::read_to_string(module)?,
        local: overlay
            .try_exists()?
            .then(|| fs::read_to_string(overlay))
            .transpose()?,
    })
}

fn check(cases: &[(&str, bool)], local: bool) -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-mod-edit-{}-{local}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::create_dir(dir.join("cue.mod"))?;
    let mut differences = Vec::new();
    for &(args, success) in cases {
        let go = run(&dir, "cue", args, local)?;
        let rust = run(&dir, env!("CARGO_BIN_EXE_cuecue"), args, local)?;
        if go.output.status.success() != success || rust != go {
            differences.push(format!(
                "cue mod edit {args}\nexpected success={success}\nGo {go:?}\nRust {rust:?}"
            ));
        }
    }
    fs::remove_dir_all(dir)?;
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    Ok(())
}

#[test]
fn edit_module() -> io::Result<()> {
    check(
        &[
            ("", true),
            ("--language-version v0.16.0", true),
            ("--language-version current", true),
            ("--language-version v0.17", false),
            ("--language-version invalid", false),
            ("--language-version v0.5.0", false),
            ("--language-version v9.9.9", false),
            ("--module example.com/renamed@v1", true),
            ("--module example.com/renamed", true),
            ("--module foo", false),
            ("--module example.com/new@v1.2.3", false),
            ("--require example.com/lib@v0.2.0", true),
            ("--require example.com/new@v2.1.0", true),
            ("--require bad", false),
            ("--require foo@v1.0.0", false),
            ("--require foo@v1", false),
            ("--drop-require example.com/lib@v0", true),
            ("--drop-require example.com/lib", true),
            ("--drop-require foo", false),
            (
                "--require example.com/new@v1.2.3 --drop-require example.com/new@v1",
                true,
            ),
            (
                "--drop-require example.com/lib@v0 --require example.com/lib@v0.4.0",
                true,
            ),
            ("--source self", true),
            ("--source invalid", false),
            ("--drop-source", true),
            ("--drop-source=false", false),
            ("--drop-source=no", false),
            ("--drop-source --source self", true),
            ("--source self --drop-source", true),
            ("--replace example.com/lib@v0=../lib", true),
            ("--replace example.com/lib@v0=example.com/fork@v0.2.0", true),
            ("--replace example.com/tmp@v1=./tmp", true),
            ("--replace example.com/lib@v0", false),
            ("--replace example.com/lib=../lib", false),
            ("--replace example.com/lib@v0=bad", false),
            ("--drop-replace example.com/lib@v0", true),
            ("--drop-replace example.com/lib", false),
            (
                "--drop-replace example.com/lib@v0 --replace example.com/lib@v0=../lib",
                true,
            ),
            (
                "--replace example.com/lib@v0=../lib --drop-replace example.com/lib@v0",
                true,
            ),
            (
                "--require example.com/new@v2.1.0 --replace example.com/new@v2=./new",
                true,
            ),
            ("--source self --require bad", false),
            ("--module bad --source invalid", false),
            ("--source invalid --module bad", false),
            (
                "--language-version v0.16.0 --source self --module example.com/renamed@v1",
                true,
            ),
            ("--source git --source self", true),
            ("--module example.com/a --module example.com/b", true),
            ("--source=git --drop-source=1 --source=self", true),
            (
                "--require example.com/foo@v1.0.0 --require example.com/foo@v1.1.0",
                true,
            ),
            (
                "--replace example.com/lib@v0=../fork --drop-replace example.com/lib@v0 --replace example.com/lib@v0=../foo",
                true,
            ),
            ("--require example.com/fork@v1.0.0+build", false),
            ("--module=example.com/lib", false),
            ("--module=local", false),
            ("--drop-require=example.com/lib@v0.1.0", false),
        ],
        false,
    )
}

#[test]
fn edit_local_replacements() -> io::Result<()> {
    check(
        &[
            ("--drop-replace example.com/lib@v0", true),
            ("--drop-replace example.com/tmp@v1", true),
            (
                "--drop-replace example.com/lib@v0 --drop-replace example.com/tmp@v1",
                true,
            ),
            ("--replace example.com/tmp@v1=../tmp2", true),
            (
                "--replace example.com/lib@v0=../lib2 --drop-replace example.com/lib@v0",
                true,
            ),
            (
                "--replace example.com/lib@v0=../lib2 --replace example.com/lib@v0=../lib3",
                true,
            ),
            (
                "--replace example.com/lib@v0=../lib2 --drop-replace bad",
                false,
            ),
            ("--source self --replace example.com/tmp@v1=../tmp2", true),
        ],
        true,
    )
}
