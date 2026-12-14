use cuecue::{Context, Error, Limits};

fn bounded() -> Context {
    let mut ctx = Context::new();
    ctx.set_limits(Limits {
        max_steps: 100_000,
        max_depth: 1_000,
        max_vertices: 100_000,
    });
    ctx
}

#[test]
fn shared_values_round_trip_under_the_same_limits() -> Result<(), Error> {
    for (case, expected_len) in [
        (
            include_str!("../../../tests/bench/cases/issues/2854-laughs.large.txtar"),
            415_201,
        ),
        (
            include_str!("../../../tests/bench/cases/issues/4512-fanin.large.txtar"),
            8_650_167,
        ),
    ] {
        let (_, src) = case
            .split_once("-- in/in.cue --\n")
            .expect("benchmark input");
        let mut ctx = bounded();
        let root = ctx.compile_str("in.cue", src)?;
        let first = ctx.export_json(root)?;
        drop(ctx);
        assert_eq!(first.len(), expected_len);
        let mut reader = bounded();
        let value = reader.compile_json(&first)?;
        assert_eq!(reader.export_json(value)?, first);
    }
    Ok(())
}

#[test]
fn data_compilation_agrees_with_json_files() -> Result<(), Error> {
    for src in [
        r##"{"z":2,"a":[-0,1.50,1e2,null,false,true],"#field":"\u03bb"}"##,
        r#"[{"b":1,"a":2},{"a":2,"b":1},{"b":1,"a":2}]"#,
        r#"{"a":{"x":1},"a":{"y":2}}"#,
        r#""\n""#,
        "null",
        "-12.75",
        "[]",
        "{}",
    ] {
        let mut ctx = bounded();
        let file = ctx.compile_str("in.json", src)?;
        let data = ctx.compile_json(src)?;
        assert_eq!(ctx.export_json(file)?, ctx.export_json(data)?, "{src}");
    }
    let mut ctx = bounded();
    assert!(ctx.compile_json("[1,]").is_err());
    let conflict = ctx.compile_json(r#"{"a":1,"a":2}"#)?;
    assert!(
        ctx.export_json(conflict)
            .expect_err("conflicting duplicate keys")
            .summary()
            .contains("conflicting values")
    );
    Ok(())
}

#[test]
fn shared_objects_can_be_constrained_independently() -> Result<(), Error> {
    let mut ctx = bounded();
    let data = ctx.compile_json(r#"{"a":{"x":1},"b":{"x":1}}"#)?;
    let constraint = ctx.compile_str("extra.cue", "a: {y:2}")?;
    let merged = ctx.unify(&[data, constraint]);
    assert_eq!(
        ctx.export_json(merged)?,
        r#"{"a":{"x":1,"y":2},"b":{"x":1}}"#
    );
    assert_eq!(ctx.export_json(data)?, r#"{"a":{"x":1},"b":{"x":1}}"#);
    Ok(())
}
