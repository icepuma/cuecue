//! Exercise add's template receiver, including errors before the first write.
#![allow(clippy::unwrap_used)]
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

#[path = "add/module.rs"]
mod module;
#[path = "add/token.rs"]
mod token;

fn add(dir: &Path, args: &[&str], template: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cuecue"))
        .current_dir(dir)
        .args(["add", "--list"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(template.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn check(dir: &Path, args: &[&str], template: &str, want: &str) {
    let out = add(dir, args, template);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), want);
}

#[test]
fn build_instance_templates() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("cue.mod")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    check(
        &dir,
        &["-n", "-p", "demo", "new.cue"],
        "{{.ID}}|{{.Dir}}|{{.ModuleFile.Language.Version}}",
        "--- new.cue\npackage demo\n\nexample.com/demo@v0:demo||v0.18.0",
    );
    assert!(!dir.join("new.cue").exists());

    let original = "package demo\nx: x\n";
    fs::write(dir.join("a.cue"), original).unwrap();
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{.ID}}|{{.ModuleFile.Module}}|{{.TargetLanguageVersion}}|{{.Err}}|",
            "{{range .BuildFiles}}{{$.RelPath .}} {{.Encoding}} {{.ExcludeReason}}{{end}}|",
            "{{with index (index .Files 0).Decls 1}}{{.Label.Name}} {{.Pos.Line}} {{eq .Value.Node .Value}}{{end}}"
        ),
        "--- a.cue\nexample.com/demo@v0|example.com/demo|v0.18.0|<nil>|a.cue cue <nil>|x 2 true",
    );

    fs::write(dir.join("_private.cue"), "not parsed").unwrap();
    fs::write(dir.join("tag.cue"), "@if(apple)\npackage demo\n").unwrap();
    fs::write(dir.join("data.json"), "{}").unwrap();
    fs::write(dir.join("README.md"), "").unwrap();
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{range .IgnoredFiles}}{{$.RelPath .}} {{.ExcludeReason.Error}} {{printf \"%T\" .Source}}\n{{end}}",
            "{{range .OrphanedFiles}}{{$.RelPath .}} {{.Encoding}} {{.ExcludeReason}}\n{{end}}",
            "{{range .UnknownFiles}}{{.Filename}} {{.ExcludeReason}}{{end}}"
        ),
        "--- a.cue\n_private.cue filename starts with a '_' <nil>\ntag.cue @if(apple) did not match []uint8\ndata.json json <nil>\nREADME.md unknown filetype",
    );
    let out = add(&dir, &["a.cue", "new.cue"], "{{\n");
    assert!(!out.status.success());
    assert_eq!(
        out.stderr,
        b"template: append:2: unclosed action started at append:1\n"
    );
    fs::write(dir.join("plain.cue"), "v: 1\n").unwrap();
    let out = add(
        &dir,
        &["a.cue", "plain.cue"],
        "{{if .User}}{{.Bad}}{{else}}y: 2{{end}}",
    );
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "template: append:1:14: executing \"append\" at <.Bad>: can't evaluate field Bad in type *build.Instance\n"
    );
    assert_eq!(fs::read_to_string(dir.join("a.cue")).unwrap(), original);
    assert!(!dir.join("new.cue").exists());
    check(&dir, &["new.cue"], "pkg: \"{{.PkgName}}\"\n", "");
    assert_eq!(
        fs::read_to_string(dir.join("new.cue")).unwrap(),
        "package demo\n\npkg: \"demo\"\n"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn package_resolution_and_types() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-resolve-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("a.cue"),
        "package a\nimport (\"strings\"\nm \"math\")\nx: y\n",
    )
    .unwrap();
    fs::write(dir.join("b.cue"), "package a\ny: 5\n").unwrap();
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{.ResolutionErr}} {{printf \"%T\" .ResolutionErr}} {{.ResolutionErr.Position.Line}}:{{.ResolutionErr.Position.Column}}\n",
            "{{with index .Files 0}}{{len .Unresolved}} {{with index .Decls 2}}{{.Value.Node.Value}} {{eq .Value.Scope (index $.Files 0)}}{{end}}{{end}}\n",
            "{{printf \"%T %T %T %T %T\" .Files .BuildFiles .Imports .Deps .ImportPos}}\n",
            "{{eq .Imports nil}} {{eq .Deps nil}} {{eq .ImportPos nil}} {{range .BuildFiles}}{{printf \"%T %#v %#v\" .Encoding .Tags .BoolTags}}\n{{end}}"
        ),
        concat!(
            "--- a.cue\nimported and not used: \"strings\" (and 1 more errors) errors.list 2:9\n",
            "1 5 true\n[]*ast.File []*build.File []*build.Instance []string map[string][]token.Pos\n",
            "true true false build.Encoding map[string]string(nil) map[string]bool{\"compact\":false}\n",
            "build.Encoding map[string]string(nil) map[string]bool{\"compact\":false}\n"
        ),
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn context_and_error_methods() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-context-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("a.cue"),
        "package demo\nimport (\"strings\"\nm \"math\")\nx:1\n",
    )
    .unwrap();
    fs::write(dir.join("tag.cue"), "// test\n@if(foo)\npackage demo\n").unwrap();
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{with .Context.NewInstance \"abc\" nil}}{{.ID}}|{{.Dir}}|{{.DirLoc}}|{{.Complete}}|{{eq .Context $.Context}}{{end}}\n",
            "{{with .ResolutionErr}}{{len .}} {{(index . 1).Position.Line}} {{range .}}{{.Position.Line}}{{end}}\n",
            "{{range .Unwrap}}{{.Message.Error}}|{{.Position.Line}}\n{{end}}{{end}}",
            "{{with (index .IgnoredFiles 0).ExcludeReason}}{{.Is nil}}|{{.Position.RelPos}}|{{.Position.Offset}}{{end}}"
        ),
        "--- a.cue\n_|abc||<nil>|true\n2 3 23\nimported and not used: \"strings\"|2\nimported and not used: \"math\" as m|3\nfalse|newline|8",
    );
    for (template, reason) in [
        (
            "{{.ReportError nil}}",
            "function ReportError has 0 return values; should be 1 or 2",
        ),
        (
            "{{.Context.NewInstance \"foo\" 1}}",
            "can't handle 1 for arg of type build.LoadFunc",
        ),
        (
            "{{.ResolutionErr.Msg}}",
            "invalid function signature for Msg: second return value should be error; is []interface {}",
        ),
    ] {
        let out = add(&dir, &["-n", "a.cue"], template);
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.trim_end().ends_with(reason), "{err}");
    }
    fs::remove_dir_all(dir).unwrap();
}
