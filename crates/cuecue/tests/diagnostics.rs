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
