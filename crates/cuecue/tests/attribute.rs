//! Attribute cases from Go CUE v0.18.0 `cue/attribute_test.go`.
use cuecue::{AttrKind, Context, Error, Selector};

#[test]
fn attributes_select_locations_and_keep_source_order() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "attr.cue",
        r#"
a: { @inner(foo), 3 } @field(foo) @field(bar)
items: ["first", {"second", @yaml(,tag="!Env")}]
if true {
    b: { @step(2a) } @step(2b)
    @step(2c)
}
if false {
    c: { @step(4a) } @step(4b)
    @step(4c)
}
"#,
    )?;
    assert_eq!(AttrKind::FIELD | AttrKind::DECL, AttrKind::VALUE);
    for (path, mask, expected) in [
        ("a", AttrKind::default(), ""),
        ("a", AttrKind::FIELD, "@field(foo) @field(bar)"),
        ("a", AttrKind::DECL, "@inner(foo)"),
        ("a", AttrKind::VALUE, "@field(foo) @field(bar) @inner(foo)"),
        ("items[1]", AttrKind::FIELD, ""),
        ("items[1]", AttrKind::DECL, r#"@yaml(,tag="!Env")"#),
        ("b", AttrKind::VALUE, "@step(2b) @step(2a)"),
        ("", AttrKind::DECL, "@step(2c)"),
    ] {
        let v = if path.is_empty() {
            root
        } else {
            ctx.lookup(root, path).expect("field")
        };
        let attrs = ctx.attributes(v, mask);
        assert!(attrs.iter().all(|a| mask.contains(a.kind())));
        assert_eq!(
            attrs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" "),
            expected,
            "{path}"
        );
    }
    let a = ctx.lookup(root, "a").expect("a");
    assert_eq!(ctx.field_attribute(a, "field").contents(), "foo");
    assert!(ctx.field_attribute(a, "inner").err().is_some());
    let absent = ctx.lookup_path_value(root, &[Selector::Field("c")]);
    assert_eq!(ctx.attributes(absent, AttrKind::VALUE), []);
    let missing = ctx.field_attribute(absent, "bar");
    let err = r#"attribute "bar" does not exist"#;
    assert_eq!(missing.err(), Some(err));
    assert_eq!(missing.kind(), AttrKind::FIELD);
    assert_eq!(missing.name(), "bar");
    assert_eq!(missing.num_args(), 0);
    assert_eq!(missing.string(0), Err(err.into()));
    assert_eq!(missing.int(0), Err(err.into()));
    assert_eq!(missing.lookup(0, ""), Err(err.into()));
    assert_eq!(missing.flag(0, ""), Err(err.into()));
    Ok(())
}

#[test]
fn arguments_keep_raw_text_and_decode_values() -> Result<(), Error> {
    let mut ctx = Context::new();
    let body = r#"a,,d=1,e="x y","f g", with spaces ,  s=  spaces in value  ,"a=b" = f(1,2),e="last",z="""#;
    let root = ctx.compile_str("attr.cue", &format!("a: 1 @foo({body}) @bar()"))?;
    let a = ctx.lookup(root, "a").expect("a");
    let attr = ctx.field_attribute(a, "foo");
    assert_eq!(attr.err(), None);
    assert_eq!(attr.contents(), body);
    assert_eq!(attr.num_args(), 10);
    assert_eq!(attr.arg(1), Some(("", "")));
    assert_eq!(attr.arg(3), Some(("e", "x y")));
    assert_eq!(attr.arg(4), Some(("f g", "")));
    assert_eq!(attr.raw_arg(6), Some("  s=  spaces in value  "));
    assert_eq!(attr.string(3), Ok(r#"e="x y""#));
    assert_eq!(attr.string(4), Ok("f g"));
    assert_eq!(attr.string(5), Ok("with spaces"));
    assert_eq!(attr.string(6), Ok("  s=  spaces in value  "));
    assert_eq!(
        attr.args(7)
            .map(|arg| (arg.key(), arg.value(), arg.as_string()))
            .collect::<Vec<_>>(),
        [
            (r#""a=b""#, "f(1,2)", "f(1,2)"),
            ("e", r#""last""#, "last"),
            ("z", r#""""#, "")
        ]
    );
    assert_eq!(attr.flag(0, "a"), Ok(true));
    assert_eq!(attr.flag(1, "a"), Ok(false));
    assert_eq!(attr.flag(0, "f g"), Ok(true));
    assert_eq!(attr.flag(0, "d"), Ok(false));
    assert_eq!(attr.lookup(0, ""), Ok(Some("a")));
    assert_eq!(attr.lookup(0, "e"), Ok(Some("x y")));
    assert_eq!(attr.lookup(4, "e"), Ok(Some("last")));
    assert_eq!(attr.lookup(0, "z"), Ok(Some("")));
    assert_eq!(attr.lookup(10, "z"), Ok(None));
    assert_eq!(attr.flag(10, "z"), Ok(false));
    assert_eq!(attr.lookup(11, "z"), Err("field does not exist".into()));
    assert_eq!(attr.flag(11, "z"), Err("field does not exist".into()));
    assert_eq!(attr.string(10), Err("field does not exist".into()));
    assert_eq!(attr.arg(10), None);
    assert_eq!(attr.raw_arg(10), None);
    assert_eq!(attr.args(11).count(), 0);
    let empty = ctx.field_attribute(a, "bar");
    assert_eq!(empty.num_args(), 1);
    assert_eq!(empty.raw_arg(0), Some(""));
    Ok(())
}

#[test]
fn integer_arguments_follow_cue_numeric_syntax() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "attr.cue",
        "a: 0 @foo(1,-4,10Mi,0xF,1.5Ki,1e3,c=1,0.5,9223372036854775808)",
    )?;
    let a = ctx.lookup(root, "a").expect("a");
    let attr = ctx.field_attribute(a, "foo");
    for (i, n) in [1, -4, 10 << 20, 15, 1536, 1000].into_iter().enumerate() {
        assert_eq!(attr.int(i), Ok(n));
    }
    assert_eq!(attr.int(6), Err(r#"illegal number start "c=1""#.into()));
    assert_eq!(attr.int(7), Err("0.5: has fractional part".into()));
    assert_eq!(
        attr.int(8),
        Err("9223372036854775808: greater than max int64".into())
    );
    assert_eq!(attr.int(9), Err("field does not exist".into()));
    Ok(())
}
