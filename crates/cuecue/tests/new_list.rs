use cuecue::{Context, Error, Selector};

#[test]
fn list_retains_bindings_defaults_and_element_paths() -> Result<(), Error> {
    let mut ctx = Context::new();
    let empty = ctx.new_list(&[]);
    assert_eq!(ctx.export_json(empty)?, "[]");
    let root = ctx.compile_str("in.cue", "a: 2\nb: {n:a+1}\nc: *4|int\nd: int")?;
    let b = ctx.lookup_field(root, "b").expect("b");
    let c = ctx.lookup_field(root, "c").expect("c");
    let list = ctx.new_list(&[b, c, b]);
    assert_eq!(ctx.export_json(list)?, r#"[{"n":3},4,{"n":3}]"#);
    for (i, element) in ctx.list_elements(list).into_iter().enumerate() {
        assert_eq!(ctx.path_string(element), format!("[{i}]"));
    }
    let five = ctx.compile_str("five.cue", "5")?;
    let filled = ctx.fill_path(list, &[Selector::Index(1)], five)?;
    assert_eq!(ctx.export_json(filled)?, r#"[{"n":3},5,{"n":3}]"#);
    assert_eq!(ctx.export_json(c)?, "4");
    assert_eq!(ctx.path_string(b), "b");
    Ok(())
}

#[test]
fn an_incomplete_element_remains_a_constraint() -> Result<(), Error> {
    let mut ctx = Context::new();
    let ty = ctx.compile_str("type.cue", "int")?;
    let list = ctx.new_list(&[ty]);
    assert!(
        ctx.export_json(list)
            .expect_err("incomplete")
            .is_incomplete()
    );
    let data = ctx.compile_str("data.cue", "[7]")?;
    let filled = ctx.unify(&[list, data]);
    assert_eq!(ctx.export_json(filled)?, "[7]");
    let longer = ctx.compile_str("other.cue", "[7,8]")?;
    let conflict = ctx.unify(&[list, longer]);
    assert!(ctx.export_json(conflict).is_err());
    Ok(())
}
