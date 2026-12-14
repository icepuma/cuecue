use super::*;

#[test]
fn template_module_versions() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-module-{}", std::process::id()));
    fs::create_dir_all(dir.join("cue.mod")).unwrap();
    fs::write(dir.join("a.cue"), "package demo\n").unwrap();
    let module = dir.join("cue.mod/module.cue");
    // Go preserves an explicit empty map, but appends versions to a nil slice.
    for (fields, want) in [
        ("custom: tool: deps: {}", "--- a.cue\ntrue true"),
        ("\"deps\": {}", "--- a.cue\nfalse true"),
    ] {
        fs::write(
            &module,
            format!("module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n{fields}\n"),
        )
        .unwrap();
        check(
            &dir,
            &["-n", "a.cue"],
            "{{eq .ModuleFile.Deps nil}} {{eq .ModuleFile.DepVersions nil}}",
            want,
        );
    }
    fs::write(
        &module,
        concat!(
            "module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n",
            "source: kind: \"self\"\n",
            "deps: {\n",
            "  \"b.example/mod@v2\": {v: \"v2.3.4\", default: true}\n",
            "  \"a.example/mod@v0\": v: \"v0.1.0\"\n",
            "}\ncustom: test: {key: \"yes\", n: 1}\n",
        ),
    )
    .unwrap();
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{with .ModuleVersion}}{{.Path}} {{.BasePath}} [{{.Version}}] ",
            "{{.IsValid}} {{.IsLocal}} {{.IsCanonical}}{{end}}\n",
            "{{with .ModuleFile}}{{.Module}} {{.QualifiedModule}} {{.ModulePath}} ",
            "{{.ModuleRootPath}} {{.MajorVersion}} {{.Source.Kind}} ",
            "{{.Custom.test.key}} {{printf \"%T\" .Custom.test.n}}\n",
            "{{.DefaultMajorVersions}} {{.DepVersions}}\n",
            "{{range $k,$d := .Deps}}{{$k}}={{$d.Version}},{{$d.Default}},{{$d.ReplaceWith}}\n",
            "{{end}}{{range .DepVersions}}{{.Path}} {{.Version}} {{.IsCanonical}} ",
            "{{.Compare $.ModuleVersion}} {{.Equal $.ModuleVersion}}\n{{end}}{{end}}",
        ),
        concat!(
            "--- a.cue\nexample.com/demo@v0 example.com/demo [] true false false\n",
            "example.com/demo example.com/demo@v0 example.com/demo example.com/demo v0 self yes int64\n",
            "map[b.example/mod:v2 example.com/demo:v0] [a.example/mod@v0.1.0 b.example/mod@v2.3.4]\n",
            "a.example/mod@v0=v0.1.0,false,\nb.example/mod@v2=v2.3.4,true,\n",
            "a.example/mod@v0 v0.1.0 true -1 false\nb.example/mod@v2 v2.3.4 true -1 false\n",
        ),
    );

    // A replacement uses the resolved version and the dependency's own module file.
    fs::write(
        &module,
        concat!(
            "module: \"example.com/demo@v1\"\nlanguage: version: \"v0.18.0\"\n",
            "deps: \"example.com/dep@v1\": v: \"v1.0.1\"\n",
        ),
    )
    .unwrap();
    fs::write(
        dir.join("cue.mod/local-module.cue"),
        "deps: \"example.com/dep@v1\": {v: \"v1.2.3\", replaceWith: \"./dep\", default: true}\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("dep/cue.mod")).unwrap();
    fs::write(
        dir.join("dep/cue.mod/module.cue"),
        "module: \"example.com/dep@v1\"\nlanguage: version: \"v0.16.0\"\n",
    )
    .unwrap();
    fs::write(dir.join("dep/a.cue"), "package dep\n").unwrap();
    fs::write(
        dir.join("a.cue"),
        "package demo\nimport \"example.com/dep\"\nx: dep\n",
    )
    .unwrap();
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{range .ModuleFile.Deps}}{{.ReplaceWith}}{{end}}|",
            "{{with index .Imports 0}}{{.Module}}|{{.ModuleVersion}}|{{.ModuleVersion.Version}}|",
            "{{.ModuleVersion.IsCanonical}}|{{.ModuleFile.QualifiedModule}}|",
            "{{.ModuleFile.Language.Version}}|",
            "{{.ModuleVersion.Equal (index $.ModuleFile.DepVersions 0)}}{{end}}"
        ),
        "--- a.cue\n./dep|example.com/dep@v1|example.com/dep@v1.2.3|v1.2.3|true|example.com/dep@v1|v0.16.0|true",
    );
    fs::remove_dir_all(&dir).unwrap();
}
