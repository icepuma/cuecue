use cuecue::{Context, Error, Path, Selector::*, parse_path};

#[test]
fn parsed_paths_keep_label_types_and_format_as_cue() -> Result<(), Error> {
    for (input, printed, expected) in [
        ("", "", vec![]),
        (r#"b["\uD800"]"#, r#"b."""#, vec![Field("b"), Field("")]),
        (
            "#Foo.a.b",
            "#Foo.a.b",
            vec![Definition("#Foo"), Field("a"), Field("b")],
        ),
        (
            r##""#Foo"["a.b"]"##,
            r##""#Foo"."a.b""##,
            vec![Field("#Foo"), Field("a.b")],
        ),
        (
            "[1][0].foo",
            "[1][0].foo",
            vec![Index(1), Index(0), Field("foo")],
        ),
        ("[0x10]", "[16]", vec![Index(16)]),
        ("3", "[3]", vec![Index(3)]),
        (r#"b["0"]"#, r#"b."0""#, vec![Field("b"), Field("0")]),
        (r#"["_hidden"]"#, r#""_hidden""#, vec![Field("_hidden")]),
        (
            "a[268435454]",
            "a[268435454]",
            vec![Field("a"), Index(268_435_454)],
        ),
        ("a // comment\n", "a", vec![Field("a")]),
    ] {
        let path = parse_path(input)?;
        assert_eq!(path.selectors(), expected, "{input}");
        assert_eq!(path.to_string(), printed, "{input}");
        assert_eq!(Path::from_selectors(expected), Some(path));
    }
    Ok(())
}

#[test]
fn path_errors_keep_go_messages_and_order() {
    for (input, expected) in [
        (
            "foo._foo",
            "invalid path: hidden label _foo not allowed; use Hid to construct a selector for hidden fields",
        ),
        ("a,", "expected 'EOF', found ','"),
        ("a: 1", "expected 'EOF', found ':'"),
        ("a.b\nc", "expected 'EOF', found 'IDENT' c"),
        ("[a]", "invalid label [a] "),
        ("(a)", "invalid label (a) "),
        ("b[0.1Ki]", "invalid string index 0.1Ki"),
        ("b[a]", "non-constant expression a"),
        ("b['1']", "invalid string index '1'"),
        (
            "b[3T]",
            "int label out of range (3000000000000 not >=0 and <= 268435454)",
        ),
        ("b[3.3]", "invalid literal 3.3"),
        ("b[true]", "invalid literal true"),
        (
            "b[9223372036854775808]",
            "integer 9223372036854775808 out of range",
        ),
        (r##"c."#Foo"##, "string literal not terminated"),
    ] {
        assert_eq!(
            parse_path(input).expect_err("invalid path").to_string(),
            expected,
            "{input}"
        );
    }
    let errors = parse_path("b[a][c]").expect_err("invalid path").diagnostics;
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].msg, "non-constant expression a");
    assert_eq!(errors[1].msg, "non-constant expression c");
    for input in ["[0,1]", "a..b"] {
        assert!(parse_path(input).is_err(), "{input}");
    }
}

#[test]
fn lookup_distinguishes_hidden_fields_from_strings_and_missing_values() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("p.cue", r#"_h: 1, "_h": 2, _#secret: 3"#)?;
    let v = ctx.lookup(root, "_h").expect("hidden field");
    assert_eq!(ctx.int64(v)?, 1);
    let hidden = ctx.lookup(root, "_#secret").expect("hidden definition");
    assert_eq!(ctx.int64(hidden)?, 3);
    assert!(parse_path("_#secret").is_err());
    let path = parse_path(r#""_h""#)?;
    let v = ctx
        .lookup_path(root, &path.selectors())
        .expect("quoted field");
    assert_eq!(ctx.int64(v)?, 2);
    assert!(
        ctx.lookup_path(root, &parse_path("absent")?.selectors())
            .is_none()
    );
    Ok(())
}

#[test]
fn append_and_optional_preserve_the_original_path() -> Result<(), Error> {
    let path = parse_path("a[2]")?;
    let extended = path
        .append([RequiredDefinition("#D"), AnyString])
        .expect("valid selectors");
    assert!(path.compare(&extended).is_lt());
    assert_eq!(path.to_string(), "a[2]");
    let optional = extended.optional();
    assert_eq!(
        optional.selectors(),
        [
            Optional("a"),
            OptionalIndex(2),
            OptionalDefinition("#D"),
            OptionalAnyString
        ]
    );
    assert_eq!(Path::from_selectors(optional.selectors()), Some(optional));
    assert_eq!(extended.selectors()[2], RequiredDefinition("#D"));
    assert!(path.append([Index(u32::MAX)]).is_none());
    Ok(())
}

#[test]
fn append_retains_invalid_selectors_and_optional_combines_their_errors() {
    let first = [
        "non-constant expression z".to_owned(),
        "invalid literal true".to_owned(),
    ];
    let last = ["non-constant expression a".to_owned()];
    let base = Path::from_selectors([Field("x"), Invalid(&first)]).expect("path");
    let path = base
        .append([Index(3), Invalid(&last), Field("y")])
        .expect("appended path");
    assert_eq!(base.selectors(), [Field("x"), Invalid(&first)]);
    assert_eq!(
        path.selectors(),
        [
            Field("x"),
            Invalid(&first),
            Index(3),
            Invalid(&last),
            Field("y")
        ]
    );
    assert!(base.compare(&path).is_lt());
    assert_eq!(Path::from_selectors(path.selectors()).as_ref(), Some(&path));
    let optional = path.optional();
    let messages = [first.as_slice(), last.as_slice()].concat();
    assert_eq!(optional.selectors(), [Invalid(&messages)]);
    assert_eq!(optional.optional(), optional);
    for p in [&path, &optional] {
        assert_eq!(p.to_string(), "_|_");
        assert_eq!(
            p.error().expect("invalid path").to_string(),
            messages.join("\n")
        );
    }
}
