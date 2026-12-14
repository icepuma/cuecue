use cuecue::{Context, Error, FrozenValue, Kind, Literal, Selector};

#[test]
fn workers_can_apply_different_inputs_to_the_same_frozen_schema() -> Result<(), Error> {
    fn assert_shareable<T: Send + Sync>() {}
    assert_shareable::<FrozenValue>();
    let mut source = Context::new();
    let schema = source.compile_str("schema.cue", "n: int & >0\ndouble: n*2\nextra: *42 | int")?;
    let frozen = source.freeze(schema);
    drop(source);
    let workers = [1, 2, 3].map(|n| {
        let schema = frozen.clone();
        std::thread::spawn(move || -> Result<(), Error> {
            assert_eq!(schema.kind(), Kind::STRUCT);
            let mut ctx = Context::new();
            let local = schema.thaw(&mut ctx);
            let data = ctx.compile_str("input.cue", &format!("n: {n}"))?;
            let result = ctx.unify(&[local, data]);
            assert_eq!(
                ctx.export_json(result)?,
                format!(r#"{{"n":{n},"double":{},"extra":42}}"#, n * 2)
            );
            Ok(())
        })
    });
    for worker in workers {
        worker.join().expect("worker completed")?;
    }
    let mut ctx = Context::new();
    let local = frozen.thaw(&mut ctx);
    let bad = ctx.compile_str("invalid.cue", "n: -1")?;
    let result = ctx.unify(&[local, bad]);
    assert!(ctx.export_json(result).is_err());
    Ok(())
}

#[test]
fn read_a_shared_field_and_override_its_default_after_thaw() -> Result<(), Error> {
    let mut src = Context::new();
    let root = src.compile_str(
        "shared.cue",
        "a: {\n// Default name.\nname: *\"first\" | string @unit(label)\n}\nb: a",
    )?;
    let field = src.lookup(root, "b.name").expect("shared field");
    let doc = src.doc(field).expect("field documentation");
    let declaration = src.source(field).expect("original field").text().to_owned();
    let frozen = src.freeze(field);
    drop(src);
    assert_eq!(
        frozen.path(),
        [Selector::Field("b"), Selector::Field("name")]
    );
    assert_eq!(frozen.doc(), Some(doc));
    assert_eq!(frozen.attribute("unit").as_deref(), Some("label"));
    assert!(matches!(frozen.literal(), Some(Literal::String(s)) if s == "first"));
    let mut dst = Context::new();
    let local = frozen.thaw(&mut dst);
    assert_eq!(dst.path_string(local), "b.name");
    assert_eq!(dst.source(local).expect("thawed field").text(), declaration);
    assert_eq!(dst.export_json(local)?, r#""first""#);
    let other = dst.compile_str("override.cue", r#""second""#)?;
    let result = dst.unify(&[local, other]);
    assert_eq!(dst.export_json(result)?, r#""second""#);
    Ok(())
}

#[test]
fn frozen_conflicts_keep_both_source_positions() -> Result<(), Error> {
    let mut src = Context::new();
    let bad = src.compile_str("bad.cue", "x: 1\nx: 2")?;
    let frozen = src.freeze(bad);
    let expected = src.export_json(bad).expect_err("conflicting fields");
    assert_eq!(expected.diagnostics[0].positions.len(), 2);
    drop(src);
    let mut dst = Context::new();
    dst.compile_str("unrelated.cue", "x: 3")?;
    let local = frozen.thaw(&mut dst);
    assert_eq!(dst.export_json(local), Err(expected));
    Ok(())
}
