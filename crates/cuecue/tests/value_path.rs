use cuecue::{Context, Error, Selector::*};

#[test]
fn selectors_preserve_label_types_and_scopes() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        r##"
#D: {"#D": [{"a.b": true}]}
_h: 1
_#H: 2
a: [string]: int
b: [...int]
c: {"*": 0}
d: {x?: int}
"##,
    )?;
    assert_eq!(ctx.path(root), []);
    for (selectors, expected) in [
        (
            vec![Definition("#D"), Field("#D"), Index(0), Field("a.b")],
            r##"#D."#D"[0]."a.b""##,
        ),
        (vec![Hidden("_h", "_")], "_h"),
        (vec![Hidden("_#H", "_")], "_#H"),
        (vec![Field("a"), AnyString], "a.[_]"),
        (vec![Field("b"), AnyIndex], "b.[_]"),
        (vec![Field("c"), Field("*")], r#"c."*""#),
    ] {
        let v = ctx.lookup_path(root, &selectors).expect("path exists");
        assert_eq!(ctx.path(v), selectors);
        assert_eq!(ctx.path_string(v), expected);
    }
    let v = ctx
        .lookup_path(root, &[Field("d"), Optional("x")])
        .expect("optional");
    assert_eq!(ctx.path(v), [Field("d"), Field("x")]);
    Ok(())
}

#[test]
fn quoted_field_names_and_indices_are_distinct() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a: [{\"x.y\": {\"[0]\": 2}}]\nb: {\"0\": 3}")?;
    for path in [
        r#"["a"][0]["x.y"]["[0]"]"#,
        r#"a[0]."x.y"."[0]""#,
        r#"a[0]["x.y"]["[0]"]"#,
    ] {
        let v = ctx.lookup(root, path).expect("quoted path");
        assert_eq!(ctx.int64(v)?, 2);
        assert_eq!(ctx.position(root, path).as_deref(), Some("./in.cue:1:14"));
    }
    let a = ctx.lookup(root, "a").expect("a");
    assert!(ctx.lookup(a, "[0]").is_some());
    assert!(ctx.lookup(root, r#"b["0"]"#).is_some());
    for path in [
        "[true]", "[null]", "[0, 1]", "['a']", "b[0]", "a[1+2]", "a[", "a..b", "a[0].x.y", "a[x]",
    ] {
        assert!(ctx.lookup(root, path).is_none(), "{path}");
    }
    Ok(())
}
