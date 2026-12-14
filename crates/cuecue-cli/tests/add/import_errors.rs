use super::*;

// Each import wraps the error from its dependency. Go keeps the outer import
// as Position and lists the other source locations in InputPositions.
const TEMPLATE: &str = concat!(
    "{{.Incomplete}} {{len .Imports}} {{printf \"%T\" .Err}}\n",
    "{{with .Err}}{{.Error}}\n{{.Position}} {{.Path}}\n",
    "{{range .InputPositions}}{{.}}\n{{end}}{{end}}",
);

fn check_import_error(name: &str, sub: Option<&str>, expected: impl FnOnce(&Path) -> String) {
    let dir = std::env::temp_dir().join(format!("cuecue-add-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    fs::create_dir(dir.join("cue.mod")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("a.cue"),
        "package demo\n\nimport dep \"example.com/demo/dep\"\nx: dep.x\n",
    )
    .unwrap();
    if let Some(src) = sub {
        fs::create_dir(dir.join("dep")).unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(
            dir.join("dep/dep.cue"),
            "package dep\nimport \"example.com/demo/sub\"\nx: sub.x\n",
        )
        .unwrap();
        fs::write(dir.join("sub/sub.cue"), src).unwrap();
    }
    let want = format!("--- a.cue\ntrue 0 *errors.wrapped\n{}", expected(&dir));
    check(&dir, &["-n", "a.cue"], TEMPLATE, &want);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_root_import() {
    check_import_error("missing-import", None, |dir| {
        let root = dir.join("a.cue");
        let root = root.display();
        format!(
            "import failed: {root}:3:8: cannot find package \"example.com/demo/dep\": cannot find module providing package example.com/demo/dep\n\
             {root}:3:8 [example.com/demo@v0]\n{root}:3:8\n"
        )
    });
}

#[test]
fn nested_import_cycle() {
    check_import_error(
        "import-cycle",
        Some("package sub\n\nimport (\n    d \"example.com/demo/dep\"\n)\nx: d.x\n"),
        |dir| {
            format!(
                "import failed: import failed: import failed: package import cycle not allowed\n\
                 {}:3:8 []\n{}:2:8\n{}:4:5\n",
                dir.join("a.cue").display(),
                dir.join("dep/dep.cue").display(),
                dir.join("sub/sub.cue").display(),
            )
        },
    );
}

#[test]
fn nested_import_syntax_error() {
    check_import_error("import-syntax", Some("package sub\n\n\nx: ]\n"), |dir| {
        format!(
            "import failed: import failed: expected operand, found ']'\n\
             {}:3:8 []\n{}:2:8\n{}:4:4\n",
            dir.join("a.cue").display(),
            dir.join("dep/dep.cue").display(),
            dir.join("sub/sub.cue").display(),
        )
    });
}

#[test]
fn qualifier_and_module_errors() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-qualifier-{}", std::process::id()));
    fs::create_dir_all(dir.join("cue.mod")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("a.cue"),
        "package demo\nimport a \"example.com/demo/missing:_\"\nx: a.x\n",
    )
    .unwrap();
    check(
        &dir,
        &["-n", "a.cue"],
        "{{.Err.Path}} {{range .Err.Unwrap}}{{eq .Cause .Unwrap}} {{.Unwrap.Message.Error}}|{{end}}",
        "--- a.cue\n[example.com/demo@v0] true cannot find package \"example.com/demo/missing\": cannot find module providing package example.com/demo/missing:_|true _ is not a valid import path qualifier in \"example.com/demo/missing:_\"|",
    );
    fs::remove_dir_all(dir).unwrap();
}
