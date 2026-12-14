//! Exercise add's template receiver, including errors before the first write.
#![allow(clippy::unwrap_used)]
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

#[path = "add/import_errors.rs"]
mod import_errors;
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
fn invalid_file_reasons_share_instance_errors() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-invalid-{}", std::process::id()));
    fs::create_dir_all(dir.join("cue.mod")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("a.cue"),
        "package demo\nimport \"example.com/demo/missing\"\nx: missing.foo\n",
    )
    .unwrap();
    fs::write(dir.join("b.cue"), "package demo\nx: 01\n").unwrap();
    check(
        &dir,
        &["-n", "b.cue"],
        concat!(
            "{{len .Files}} {{len .BuildFiles}} {{eq .ImportPaths nil}} {{eq .ImportPos nil}} ",
            "{{.Incomplete}} {{.Err}}|{{.Complete}} {{.Incomplete}} {{eq .ImportPaths nil}} {{eq .ImportPos nil}}"
        ),
        "--- b.cue\n0 1 true true false illegal integer number|illegal integer number true false false",
    );
    let out = add(&dir, &["-n", "a.cue"], "{{.Err.Unwrap}}");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("can't evaluate field Unwrap in type errors.Error")
    );
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{$f := index .InvalidFiles 0}}{{eq .Err $f.ExcludeReason}} ",
            "{{eq .Err.Position.Filename $f.Filename}} {{.Err.Position.Line}} ",
            "{{.Err.Position.Column}} {{.Err.Position.Scanned}} {{.Err}}",
        ),
        "--- a.cue\ntrue true 2 4 false illegal integer number",
    );
    fs::write(dir.join("c.cue"), "package demo\ny: 02\nz: 03\n").unwrap();
    check(
        &dir,
        &["-n", "c.cue"],
        concat!(
            "{{$first := (index .InvalidFiles 0).ExcludeReason}}",
            "{{$last := (index .InvalidFiles 1).ExcludeReason}}",
            r#"{{printf "%T/%T" $first $last}} {{eq $first (index .Err 0)}} "#,
            "{{len $last}} {{.Err}}|",
            "{{range $i, $e := .Err}}{{eq $e (index $last $i)}}:{{$e.Position.Line}};{{end}}",
            "{{eq (index $last 1).Position.File (index $last 2).Position.File}}",
        ),
        "--- c.cue\n*errors.posError/errors.list true 3 illegal integer number (and 2 more errors)|true:2;true:2;true:3;true",
    );
    check(
        &dir,
        &["-n", "-p", "demo", "new.cue"],
        "{{eq .Err nil}} {{len (index .InvalidFiles 1).ExcludeReason}}",
        "--- new.cue\npackage demo\n\ntrue 3",
    );
    fs::remove_dir_all(dir).unwrap();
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

#[test]
fn template_changes_share_one_build_instance() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-mutate-{}", std::process::id()));
    fs::create_dir_all(dir.join("cue.mod")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    let args = ["-n", "-p", "demo", "new.cue"];
    check(
        &dir,
        &["-n", "-p", "demo", "zz1.cue", "zz2.cue"],
        r#"{{len .Files}} {{.AddFile "a.cue" "package demo"}} {{len .Files}} {{len .BuildFiles}}"#,
        "--- zz1.cue\npackage demo\n\n0 <nil> 1 0--- zz2.cue\npackage demo\n\n1 <nil> 2 0",
    );
    check(
        &dir,
        &args,
        concat!(
            r#"{{.AddFile "a.cue" "package other\nx:y"}} {{$f := index .Files 0}}"#,
            r#"{{$id := (index $f.Decls 1).Value}}{{len $f.Unresolved}} {{eq $id.Node nil}} "#,
            r#"{{.AddFile "b.cue" "package other\ny:2"}} {{.Complete}} {{len $f.Unresolved}} "#,
            r#"{{eq $id.Node (index (index .Files 1).Decls 1).Value}} {{eq $id.Scope $f}} {{.ID}} "#,
            r#"{{with .Context.NewInstance "abc" nil}}{{.AddSyntax $f}} {{eq (index .Files 0) $f}} {{.ID}}{{end}}"#
        ),
        "--- new.cue\npackage demo\n\n<nil> 2 true <nil> <nil> 1 true true example.com/demo@v0:other <nil> true :other",
    );
    check(
        &dir,
        &args,
        concat!(
            r#"{{.AddFile "a.cue" "package demo\nimport \"strings\""}} {{.ImportPaths}}|"#,
            r#"{{.Complete}} {{.ImportPaths}} {{.ResolutionErr}} {{.ImportPos}} {{.Incomplete}}"#
        ),
        "--- new.cue\npackage demo\n\n<nil> []|<nil> [strings] imported and not used: \"strings\" map[strings:[a.cue:2:8]] false",
    );
    check(
        &dir,
        &args,
        concat!(
            r#"{{.AddFile "a.cue" "package demo\nx:"}} {{.Err.Position}} {{.Err.Position.Scanned}} {{.Err.Position.RelPos}}|"#,
            r#"{{.AddFile "b.cue" true}} {{len .Err}} {{.Err.Err}} {{len .Err.Unwrap}} {{.Incomplete}} "#,
            r#"{{$err := .Complete}}{{.Incomplete}} {{len .Files}}"#
        ),
        "--- new.cue\npackage demo\n\nexpected operand, found 'EOF' a.cue:2:3 true nospace|error adding file: invalid source type bool 2 expected operand, found 'EOF' (and 1 more errors) 2 false true 0",
    );
    check(
        &dir,
        &args,
        concat!(
            r#"{{.AddFile "a.cue" "package demo\n// Hello\n// World\nx:1 // end\n"}} "#,
            r#"{{with index (index .Files 0).Decls 1}}{{.Pos.File.FSLoc.IsZero}} "#,
            r#"{{range .Comments}}{{printf "%T/%q" .Position .Text}} {{.Doc}} {{.Line}} {{.Pos}} {{.End}};{{end}}{{end}}"#
        ),
        "--- new.cue\npackage demo\n\n<nil> true int8/\"Hello\\nWorld\\n\" true false a.cue:2:1 a.cue:3:9;int8/\"end\\n\" false true a.cue:4:5 a.cue:4:11;",
    );
    fs::write(dir.join("base.cue"), "package demo\nx:1\n").unwrap();
    check(
        &dir,
        &["-n", "base.cue"],
        concat!(
            r#"{{.AddFile "new.cue" "package other"}} {{.Err.Position}} {{.Incomplete}} "#,
            r#"{{$err := .Complete}}{{.Incomplete}} {{len .Files}} {{.AddSyntax (index .Files 0)}} {{eq (index .Files 0) (index .Files 1)}}"#
        ),
        "--- base.cue\npackage name \"other\" conflicts with previous package name \"demo\" new.cue:1:1 false false 1 <nil> true",
    );
    let out = add(&dir, &["base.cue"], "{{.AddSyntax nil}}");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(
        "error calling AddSyntax: runtime error: invalid memory address or nil pointer dereference"
    ));
    assert_eq!(
        fs::read_to_string(dir.join("base.cue")).unwrap(),
        "package demo\nx:1\n"
    );
    assert!(!dir.join("new.cue").exists());
    fs::remove_dir_all(dir).unwrap();
}
