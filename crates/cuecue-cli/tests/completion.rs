//! Compare the generated scripts and the completion protocol with cue v0.18.0.
use std::process::Command;

fn check(args: &[&str]) -> std::io::Result<()> {
    let run = |bin: &str| Command::new(bin).args(args).output();
    let go = run("cue")?;
    let rust = run(env!("CARGO_BIN_EXE_cuecue"))?;
    assert_eq!(rust.status.code(), go.status.code(), "{args:?}");
    assert_eq!(
        String::from_utf8_lossy(&rust.stderr),
        String::from_utf8_lossy(&go.stderr),
        "{args:?}"
    );
    if rust.stdout != go.stdout {
        let line = rust
            .stdout
            .iter()
            .zip(&go.stdout)
            .take_while(|(a, b)| a == b)
            .filter(|(a, _)| **a == b'\n')
            .count()
            + 1;
        return Err(std::io::Error::other(format!(
            "{args:?}: stdout differs at line {line}"
        )));
    }
    Ok(())
}

#[test]
fn shell_scripts() -> std::io::Result<()> {
    for shell in ["bash", "zsh", "fish", "powershell"] {
        check(&["completion", shell])?;
    }
    for args in [
        &["completion"][..],
        &["completion", "sh"],
        &["completion", "bash", "zsh"],
        &["completion", "--help"],
        &["completion", "--not-a-flag"],
    ] {
        check(args)?;
    }
    Ok(())
}

#[test]
fn shell_candidates_and_directives() -> std::io::Result<()> {
    for cmd in ["__complete", "__completeNoDesc"] {
        check(&["-C", ".", cmd, "e"])?;
        for args in [
            &[][..],
            &[""],
            &["e"],
            &["--help"],
            &["-"],
            &["--"],
            &["completion", ""],
            &["completion", "p"],
            &["completion", "bash", ""],
            &["eval", ""],
            &["eval", "-"],
            &["eval", "--out", ""],
            &["eval", "--out=y"],
            &["export", "--out", "json", "--"],
            &["get", ""],
            &["get", "go", "--"],
            &["help", ""],
            &["mod", ""],
            &["mod", "edit", "--"],
            &["bad", ""],
        ] {
            check(&[&[cmd][..], args].concat())?;
        }
    }
    Ok(())
}

#[test]
fn suggestions_exclude_hidden_commands_and_use_cobra_order() -> std::io::Result<()> {
    for name in [
        "vetz",
        "getz",
        "completionz",
        "EX",
        "CMD",
        "ad",
        "REFACTOR",
        "fíx",
    ] {
        check(&[name])?;
    }
    Ok(())
}
