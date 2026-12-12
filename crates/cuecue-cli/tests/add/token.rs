use super::*;

#[test]
fn template_token_positions() {
    let dir = std::env::temp_dir().join(format!("cuecue-add-token-{}", std::process::id()));
    fs::create_dir_all(dir.join("cue.mod")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"example.com/demo\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("a.cue"),
        "package demo\nimport s \"strings\"\n\nx: [\"é\", s.ToUpper(\"a\")]\n",
    )
    .unwrap();

    // Offsets and columns count bytes, even after a multibyte rune.
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{with index (index .Files 0).Decls 2}}",
            "{{.Pos.IsValid}} {{.Pos.HasAbsPos}} {{.Pos.HasRelPos}} ",
            "{{.Pos.RelPos}} {{.Pos.IsNewline}} {{.Pos.Scanned}}|",
            "{{.End.Offset}} {{.End.Line}} {{.End.Column}} {{.End.RelPos.String}}|",
            "{{with .Pos.Position}}{{printf \"%T/%T\" . .Offset}} ",
            "{{.Offset}} {{.Line}} {{.Column}} {{eq .String (print .)}}{{end}}{{end}}",
        ),
        "--- a.cue\ntrue true true section true true|58 4 26 nospace|token.Position/int 33 4 1 true",
    );
    // NoPos sorts last. A relative position is valid without a file.
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{with index (index .Files 0).Decls 2}}",
            "{{.Pos.Before .End}} {{.End.Compare .Pos}} {{.Pos.Compare .Label.Pos}} ",
            "{{.Equal.Compare .Pos}}|",
            "{{with .Equal}}{{.}} {{.IsValid}} {{.File}} {{.Position}} {{.RelPos}} ",
            "{{.HasAbsPos}} {{.HasRelPos}}{{end}}|",
            "{{with .Pos.RelPos.Pos}}{{.}} {{.IsValid}} {{.HasAbsPos}} ",
            "{{.HasRelPos}} {{.IsNewline}}{{end}}|",
            "{{with .Pos}}{{(.Add -1).Line}} {{((.Add 100).Add -100).Offset}} ",
            "{{(.Add 100).Column}} {{(.WithComma true).HasComma}} ",
            "{{(.WithScanned false).Scanned}} {{(.WithRel 3).RelPos}} ",
            "{{(.WithRel .RelPos).RelPos}}{{end}}{{end}}",
        ),
        "--- a.cue\ntrue 1 0 1|- false <nil> - invalid false false|- true false true true|3 33 27 true false blank section",
    );
    // Named imports start at the alias, and all positions share a file.
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{with index (index .ImportPos \"strings\") 0}}",
            "{{.Offset}} {{.RelPos}} {{.LanguageVersion}} {{.Experiment.AliasV2}}|",
            "{{.File.Base}} {{.File.Size}} {{.File.LineCount}} {{.File.Lines}} ",
            "{{eq .Filename .File.Name}} {{eq .File (index $.Files 0).Pos.File}}{{end}}|",
            "{{range (index (index .Files 0).Decls 2).Value.Elts}}",
            "{{.Pos.Column}} {{.Pos.RelPos}} {{.Pos.HasComma}} {{.End.HasComma}};{{end}}",
        ),
        "--- a.cue\n20 blank v0.18.0 true|1 59 4 [0 13 32 33] true true|5 nospace false false;11 blank true false;",
    );
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{with index (index .Files 0).Decls 2}}",
            "{{eq .Pos .Label.Pos}} {{eq .Pos.Position .Label.Pos.Position}} ",
            "{{eq .Pos.RelPos .Label.Pos.RelPos}} {{eq .Pos .End}} ",
            "{{eq .Pos (.Pos.WithComma true)}} {{eq .Pos.RelPos.Pos.File nil}} ",
            "{{.Pos.File.FSLoc.IsZero}} {{eq .Pos.File.FSLoc.String .Pos.Filename}}{{end}}",
        ),
        "--- a.cue\ntrue true true false false true false true",
    );
    // RelPos has an integer kind and a String method. Range preserves its type.
    check(
        &dir,
        &["-n", "a.cue"],
        concat!(
            "{{with (index .Files 0).Pos}}{{eq .RelPos 2}} {{lt .RelPos 4}} ",
            "{{printf \"%T/%d/%v/%#v/%q/%x\" .RelPos .RelPos .RelPos .RelPos .RelPos .RelPos}}|",
            "{{range .RelPos}}{{printf \"%T\" .}}={{.}} {{end}}{{index \"abcdef\" .RelPos}}|",
            "{{if (.WithRel 0).RelPos}}yes{{else}}no{{end}}{{end}}",
        ),
        concat!(
            "--- a.cue\ntrue true token.RelPos/2/nospace/2/\"nospace\"/6e6f7370616365|",
            "token.RelPos=invalid token.RelPos=elided 99|no",
        ),
    );
    // Go templates cannot use pointer methods on a returned struct value.
    let err = add(
        &dir,
        &["-n", "a.cue"],
        "{{with (index .Files 0).Pos.Position}}{{.IsValid}}{{end}}",
    );
    assert!(!err.status.success());
    assert!(
        String::from_utf8(err.stderr)
            .unwrap()
            .ends_with("can't evaluate field IsValid in type token.Position\n")
    );
    fs::remove_dir_all(dir).unwrap();
}
