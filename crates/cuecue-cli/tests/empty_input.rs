//! Compare package selection before import filters and tag injection with Go CUE.
use std::fs;
use std::io;
use std::process::Command;

#[test]
fn empty_package_arguments() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-empty-input-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let check = |args: &[&str], valid: bool| -> io::Result<()> {
        let run = |bin: &str| {
            Command::new(bin)
                .current_dir(&dir)
                .env("CUE_REGISTRY", "none")
                .args(args)
                .output()
        };
        let go = run("cue")?;
        assert_eq!(go.status.success(), valid, "{args:?} {go:?}");
        assert_eq!(run(env!("CARGO_BIN_EXE_cuecue"))?, go, "{args:?}");
        Ok(())
    };
    for args in [
        &["import"][..],
        &["import", "."],
        &["import", "json"],
        &["import", "proto"],
        &["import", "binary", "--ext", "bin"],
        &["import", "./..."],
        &["import", "-p", "foo", "./..."],
        &["eval", "-t", "prod"],
        &["eval", "-t", "prod=true"],
        &["eval", "-t", "prod", "-t", "dev"],
        &["eval", "-t", "prod", "./..."],
        &["eval", "-t", "prod", "./missing"],
        &["eval", "-t", "prod", "missing.cue"],
        &["eval", "-t", "prod", ":_"],
        &["export", "-t", "prod"],
        &["def", "-t", "prod"],
        &["vet", "-t", "prod"],
    ] {
        check(args, false)?;
    }

    // Only directories with files count as packages, even if a filter
    // excludes all their files. Multiple unnamed packages require -p.
    fs::create_dir(dir.join("sub"))?;
    fs::write(dir.join("sub/x.json"), r#"{"x":1}"#)?;
    check(&["import", "-o", "-"], false)?;
    check(&["import", "-o", "-", "./..."], true)?;
    fs::write(dir.join("README.md"), "# package")?;
    check(&["import", "-o", "-"], true)?;
    check(&["import", "-o", "-", "./..."], false)?;
    check(&["import", "-p", "foo", "-o", "-", "./..."], true)?;
    check(&["eval", "-t", "prod"], false)?;
    fs::write(
        dir.join("sub/p.cue"),
        "package p\nx: string @tag(x,short=prod)\n",
    )?;
    check(&["eval", "-t", "prod", ".", "./sub"], false)?;
    check(&["eval", "-t", "prod", "./sub"], true)?;
    check(&["import", "-p", "other", "-o", "-", "./sub"], false)?;
    fs::write(dir.join("sub/x.json"), "{}")?;
    check(&["import", "-p", "p", "-o", "-", "./sub"], true)?;
    fs::write(dir.join("sub/p.cue"), "@if(prod)\npackage p\nx: 1\n")?;
    check(&["eval", "-t", "prod", "sub/..."], false)?;
    for src in ["package p\nx: ", "package p\nx: [\n"] {
        fs::write(dir.join("p.cue"), src)?;
        check(&["import", "."], false)?;
        check(&["eval", "-t", "prod", "."], false)?;
        check(&["eval", "-t", "prod", "p.cue"], false)?;
    }
    fs::remove_dir_all(dir)
}
