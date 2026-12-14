use cuecue::{Context, Error};

fn failure(src: &str) -> Error {
    let mut ctx = Context::new();
    let value = ctx.compile_str("input.cue", src).expect("valid syntax");
    ctx.export_json(value).expect_err("invalid value")
}

#[test]
fn conflict_keeps_both_inputs() {
    let error = failure("x:1\nx:2");
    let d = &error.diagnostics[0];
    assert_eq!(d.primary_position(), None);
    let inputs: Vec<_> = d.notes().map(|n| n.position).collect();
    assert_eq!(inputs, ["./input.cue:1:3", "./input.cue:2:3"]);
    assert_eq!(d.help, None);
}

#[test]
fn missing_field_help_is_separate_from_cue_text() {
    let error = failure("cfg:{port:80}\nx:cfg.porr");
    let d = &error.diagnostics[0];
    assert_eq!(d.help.as_deref(), Some("Did you mean port?"));
    assert_eq!(d.primary_position(), Some("./input.cue:2:7"));
    assert_eq!(
        d.notes().map(|n| n.position).collect::<Vec<_>>(),
        ["./input.cue:1:1"]
    );
    assert_eq!(
        error.to_string(),
        "x: undefined field: porr:\n    ./input.cue:2:7\n    ./input.cue:1:1"
    );
}

#[test]
fn only_suggest_unique_public_fields() {
    for (fields, name, candidate) in [
        ("port:1", "por", Some("port")),
        ("port:1", "ports", Some("port")),
        ("café:1", "cafe", Some("café")),
        ("port:1,post:2", "pott", None),
        ("port:1", "host", None),
        ("_port:1,#port:2,port?:3", "porr", None),
    ] {
        let error = failure(&format!("cfg:{{{fields}}}\nx:cfg.{name}"));
        assert_eq!(
            error.diagnostics[0].help,
            candidate.map(|s| format!("Did you mean {s}?")),
            "{fields}"
        );
    }
}

#[cfg(feature = "codespan-reporting")]
#[test]
fn codespan_resolves_byte_columns_and_carries_help() {
    use codespan_reporting::{diagnostic::LabelStyle, files::SimpleFiles};
    let src = "cfg:{port:80}\nπ:cfg.porr";
    let error = failure(src);
    let mut files = SimpleFiles::new();
    let id = files.add("input.cue", src);
    let d = &error.diagnostics[0];
    let report = d.to_codespan(&files, |name| (name == "./input.cue").then_some(id));
    assert_eq!(report.message, "π: undefined field: porr");
    assert_eq!(report.notes, ["Did you mean port?"]);
    assert_eq!(report.labels.len(), 2);
    assert_eq!(report.labels[0].style, LabelStyle::Primary);
    assert_eq!(
        report.labels[0].range.start,
        src.find("porr").expect("selector")
    );
    assert_eq!(report.labels[1].style, LabelStyle::Secondary);
    assert_eq!(report.labels[1].range, 0..1);
}

#[cfg(feature = "codespan-reporting")]
#[test]
fn codespan_preserves_unresolved_inputs_and_utf8_boundaries() {
    use codespan_reporting::{diagnostic::LabelStyle, files::SimpleFiles};
    let mut files = SimpleFiles::new();
    let id = files.add("a:b", "π\n");
    let mut d = failure("x:1\nx:2").diagnostics.remove(0);
    d.positions = ["a:b:1:1", "a:b:1:2", "a:b:2:1", "other:1:1", "1:0"]
        .map(String::from)
        .into();
    let report = d.to_codespan(&files, |name| (name == "a:b").then_some(id));
    assert_eq!(report.notes, ["a:b:1:2", "other:1:1", "1:0"]);
    assert_eq!(report.labels.len(), 2);
    assert_eq!(report.labels[0].range, 0..2);
    assert_eq!(report.labels[1].range, 3..3);
    assert!(
        report
            .labels
            .iter()
            .all(|l| l.style == LabelStyle::Secondary)
    );
}

#[test]
fn import_errors_keep_their_structured_positions() {
    use cuecue::{ArgOptions, Loader, MemFs};

    let mut fs = MemFs::new();
    fs.insert(
        "cue.mod/module.cue",
        r#"module: "mod.com"
language: version: "v0.18.0""#,
    );
    fs.insert(
        "root.cue",
        "package root\n\nimport \"mod.com/x\"\nroot: x.y",
    );
    fs.insert("x/y.cue", "package y\ny: 5");
    let loader = Loader::new(&fs, "");
    let args = [".".to_owned()];
    let original = loader.load_args(&args).expect_err("wrong package");
    let mut ctx = Context::new();
    let err = ctx
        .load_instances(&loader, &args, &ArgOptions::default())
        .expect_err("wrong package");
    assert_eq!(err.to_string(), original.to_string());
    let diagnostic = &err.diagnostics[0];
    assert_eq!(diagnostic.msg, original.message());
    assert_eq!(diagnostic.primary_position(), Some("./root.cue:3:8"));
}

#[test]
fn module_errors_keep_each_primary_position() {
    let mut fs = cuecue::MemFs::new();
    fs.insert("root.cue", "package root\nx: 1");
    fs.insert(
        "cue.mod/module.cue",
        "language: version: \"v0.18.0\"\nmodule: string\nfoo: X + 1",
    );
    let err = Context::new()
        .load(&fs, "", &[".".into()])
        .expect_err("invalid module");
    let prefix = "invalid module file syntax";
    let first = format!("{prefix}: references not allowed in data mode");
    let second = format!("{prefix}: expressions not allowed in data mode");
    assert_eq!(
        err.to_string(),
        format!("{first}:\n    ./cue.mod/module.cue:2:9\n{second}:\n    ./cue.mod/module.cue:3:6")
    );
    assert_eq!(err.diagnostics.len(), 2);
    for (d, (msg, pos)) in err.diagnostics.iter().zip([
        (first, "./cue.mod/module.cue:2:9"),
        (second, "./cue.mod/module.cue:3:6"),
    ]) {
        assert_eq!(d.msg, msg);
        assert_eq!(d.primary_position(), Some(pos));
        assert_eq!(d.positions.len(), 1);
    }
}
