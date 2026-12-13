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

#[test]
fn lookup_errors_retain_the_parent_and_existence() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "a: {b?:1, c!:2, _h:1}\nd: close({x:1})\nl: [1]\ne: 1 & 2\no: [...int]\nt: d",
    )?;
    for (field, sel, msg, incomplete) in [
        ("a", Field("q"), "q", true),
        ("a", Field("b"), "b", true),
        ("a", Field("c"), "c", true),
        ("a", Optional("z"), "z?", true),
        ("a", Required("a.b"), "\"a.b\"!", true),
        ("a", AnyString, "[_]", true),
        ("d", Field("z"), "z", false),
        ("l", Index(1), "1", false),
        ("l", OptionalIndex(1), "1?", false),
        ("l", RequiredIndex(1), "1!", false),
        ("l", AnyIndex, "[_]", false),
        ("o", Index(2), "2", true),
        (
            "a",
            Hidden("_h", "wrong"),
            "_h in package \"wrong\"; hidden fields are scoped by package, and this value has _h in package \"_\"",
            true,
        ),
    ] {
        let v = ctx.lookup_path_value(root, &[Field(field), sel, Field("ignored")]);
        assert!(!ctx.exists(v), "{field} {sel:?}");
        assert_eq!(ctx.path_string(v), field);
        let err = ctx.value_err(v).expect("missing selector");
        let d = &ctx.task_error(&err).diagnostics[0];
        assert_eq!(d.path, field);
        assert_eq!(d.msg, format!("field not found: {msg}"));
        assert_eq!(d.incomplete, incomplete, "{field} {sel:?}");
        assert!(d.positions.is_empty(), "{d:?}");
    }
    for (sel, expected) in [
        (
            Pattern,
            "cannot look up pattern constraints other than AnyString or AnyIndex",
        ),
        (
            Index(u32::MAX),
            "int label out of range (4294967295 not >=0 and <= 268435454)",
        ),
    ] {
        let v = ctx.lookup_path_value(root, &[Field("a"), sel]);
        assert!(ctx.exists(v));
        let err = ctx.value_err(v).expect("invalid selector");
        assert_eq!(ctx.task_error(&err).diagnostics[0].msg, expected);
    }
    let v = ctx.lookup_path_value(root, &[Field("e")]);
    assert!(ctx.exists(v));
    assert!(ctx.value_err(v).is_some());
    let v = ctx.lookup_path_value(root, &[Field("t"), Field("x"), Field("z")]);
    assert_eq!(ctx.path_string(v), "t.x");
    let err = ctx.value_err(v).expect("scalar has no fields");
    let d = &ctx.task_error(&err).diagnostics[0];
    assert_eq!(d.path, "t.x");
    assert_eq!(d.positions, ["./in.cue:2:13"]);
    Ok(())
}

#[test]
fn index_constraints_do_not_extend_the_list() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a:[1,...int]\nb:[...]\nc:[1,...int] & [1]")?;
    for sel in [OptionalIndex(3), RequiredIndex(3)] {
        let v = ctx.lookup_path_value(root, &[Field("a"), sel]);
        assert!(ctx.exists(v));
        assert_eq!(ctx.path_string(v), "a[3]");
        assert_eq!(ctx.incomplete_kind(v), cuecue::Kind::INT);
        let v = ctx.lookup_path_value(root, &[Field("b"), sel]);
        assert_eq!(ctx.incomplete_kind(v), cuecue::Kind::TOP);
        assert!(ctx.lookup_path(root, &[Field("c"), sel]).is_none());
    }
    assert!(ctx.lookup(root, "a[3]").is_none());
    let v = ctx.lookup_path_value(root, &[Field("a"), RequiredIndex(0)]);
    assert_eq!(ctx.int64(v)?, 1);
    Ok(())
}
