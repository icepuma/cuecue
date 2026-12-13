//! Compare argument parsing and the order of flag errors with Go CUE.
use std::io::{self, Write as _};
use std::process::{Command, Output, Stdio};

const RUST: &str = env!("CARGO_BIN_EXE_cuecue");

fn run(bin: &str, args: &[&str]) -> io::Result<Output> {
    let mut child = Command::new(bin)
        .args(args)
        .env("CUE_REGISTRY", "none")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Help and flag errors can close stdin before the write.
    if let Some(mut stdin) = child.stdin.take()
        && let Err(e) = stdin.write_all(b"a: 1\n")
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(e);
    }
    child.wait_with_output()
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
