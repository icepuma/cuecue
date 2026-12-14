//! References from Go CUE’s `definitions/explicitopen` file `issues.cue`.
use cuecue::Context;

#[test]
fn forward_references_and_selected_disjuncts_stay_open() -> Result<(), cuecue::Error> {
    for (source, expected) in [
        (
            "#B:{x:2}\nZ:w\nw:#B...\nc:#B...\nc:Z\nm:c & {y:3}",
            r#"{"Z":{"x":2},"w":{"x":2},"c":{"x":2},"m":{"x":2,"y":3}}"#,
        ),
        (
            "#A:{x:1}\n#B:{x:2}\n_D:#A | #B\nv:#B...\nv:_D...\nc:#B...\nc:v\nm:c & {y:3}",
            r#"{"v":{"x":2},"c":{"x":2},"m":{"x":2,"y":3}}"#,
        ),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", &format!("@experiment(explicitopen)\n{source}"))?;
        let json = ctx.export_json(root)?;
        assert_eq!(json, expected, "{source}");
    }
    Ok(())
}

#[test]
fn definitions_close_open_references_again() -> Result<(), Box<dyn std::error::Error>> {
    for source in [
        "c:#B...\nc:_D...\nZ:c\nZ:#B\nm:Z & {y:3}",
        "v:#B...\nv:_D\nc:#B...\nc:v\nm:c & {y:3}",
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str(
            "in.cue",
            &format!("@experiment(explicitopen)\n#A:{{x:1}}\n#B:{{x:2}}\n_D:#A | #B\n{source}"),
        )?;
        let Err(mut err) = ctx.export_json(root) else {
            return Err(format!("expected a closed definition in {source}").into());
        };
        err.sanitize(std::path::Path::new("."));
        let messages: Vec<_> = err
            .diagnostics
            .iter()
            .map(|d| (d.path.as_str(), d.msg.as_str()))
            .collect();
        assert_eq!(
            messages,
            [
                ("m", "2 errors in empty disjunction:"),
                ("m.x", "conflicting values 1 and 2"),
                ("m.y", "field not allowed"),
            ],
            "{source}"
        );
    }
    Ok(())
}

#[test]
fn queued_reference_keeps_its_original_source() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "@experiment(explicitopen)\n#A:{x:1}\n#B:{x:2}\nc:a\nc:b\nc:F\na:b...\nb:#B\nF:*#A|{x:2,y:3}",
    )?;
    let Err(mut err) = ctx.export_json(root) else {
        return Err("expected the reference to b to close c".into());
    };
    err.sanitize(std::path::Path::new("."));
    let conflict = &err.diagnostics[1];
    assert_eq!(conflict.path, "c.x");
    assert_eq!(conflict.msg, "conflicting values 1 and 2");
    assert_eq!(
        conflict.positions,
        [
            "./in.cue:2:7",
            "./in.cue:3:7",
            "./in.cue:5:3",
            "./in.cue:6:3",
            "./in.cue:8:3",
            "./in.cue:9:4"
        ]
    );
    Ok(())
}
