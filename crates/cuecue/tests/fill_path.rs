//! Cases from Go CUE v0.18.0 `cue/types_test.go`, `TestFillPath`.
use cuecue::{
    Context, Error, Selector,
    Selector::{
        AnyIndex, AnyString, Definition, Field, Hidden, Index, Optional, Pattern, Required,
    },
};

#[test]
fn fill_values() -> Result<(), Error> {
    let cases: &[(&str, &[Selector<'_>], &str, &str)] = &[
        (
            "foo: int, bar: foo",
            &[Field("foo")],
            "3",
            r#"{"foo":3,"bar":3}"#,
        ),
        (
            "\"#foo\"~(X): int, bar: X",
            &[Field("#foo")],
            "3",
            r##"{"#foo":3,"bar":3}"##,
        ),
        (
            "\"#foo\"~(X): foo: int, bar: X.foo",
            &[Field("#foo"), Field("foo")],
            "3",
            r##"{"#foo":{"foo":3},"bar":3}"##,
        ),
        (
            "foo: #foo: int, bar: foo.#foo",
            &[Field("foo"), Definition("#foo")],
            "3",
            r#"{"foo":{},"bar":3}"#,
        ),
        (
            "foo: _foo: int, bar: foo._foo",
            &[Field("foo"), Hidden("_foo", "_")],
            "3",
            r#"{"foo":{},"bar":3}"#,
        ),
        ("string", &[], "\"foo\"", r#""foo""#),
        (
            "foo: _",
            &[Field("foo")],
            "bar: \"baz\"",
            r#"{"foo":{"bar":"baz"}}"#,
        ),
        ("[...int]", &[Index(0)], "1", "[1]"),
        ("[1, ...int]", &[Index(1)], "1", "[1,1]"),
        (
            "a: {b: v: int, c: v: int}",
            &[Field("a"), AnyString, Field("v")],
            "1",
            r#"{"a":{"b":{"v":1},"c":{"v":1}}}"#,
        ),
        (
            "a: [_]",
            &[Field("a"), AnyIndex, Field("b")],
            "1",
            r#"{"a":[{"b":1}]}"#,
        ),
        ("a: 1", &[Optional("b")], "1", r#"{"a":1}"#),
        ("b: int", &[Optional("b")], "1", r#"{"b":1}"#),
        ("b: int", &[Required("b")], "1", r#"{"b":1}"#),
        (
            "a: [1,2,...]",
            &[Field("a"), Index(2)],
            "3",
            r#"{"a":[1,2,3]}"#,
        ),
    ];
    for &(source, path, input, want) in cases {
        let mut ctx = Context::new();
        let base = ctx.compile_str("base.cue", source)?;
        let value = ctx.compile_str("input.cue", input)?;
        let filled = ctx.fill_path(base, path, value)?;
        assert_eq!(
            ctx.export_json(filled),
            Ok(want.to_owned()),
            "{source} {path:?}"
        );
    }
    Ok(())
}

#[test]
fn references_keep_their_scope() -> Result<(), Error> {
    let mut ctx = Context::new();
    let base = ctx.compile_str("base.cue", "x: 2, foo: {x: 1, bar: int}")?;
    let foo = ctx.lookup_field(base, "foo").expect("foo");
    for (scope, n) in [(foo, 1), (base, 2)] {
        let input = ctx.compile_expr(scope, "x")?;
        let filled = ctx.fill_path(base, &[Field("foo"), Field("bar")], input)?;
        let bar = ctx.lookup(filled, "foo.bar").expect("foo.bar");
        assert_eq!(ctx.export_json(bar)?, n.to_string());
    }
    assert!(ctx.export_json(base).is_err());
    let schema = ctx.compile_str("schema.cue", "#Schema: spec!: group!: string")?;
    let value = ctx.lookup(schema, "#Schema").expect("#Schema");
    let base = ctx.compile_str(
        "config.cue",
        "_schema: _\n_schema...\napiVersion: \"foo\"\nspec: group: \"foo\"",
    )?;
    let filled = ctx.fill_path(base, &[Hidden("_schema", "_")], value)?;
    assert_eq!(
        ctx.export_json(filled)?,
        r#"{"spec":{"group":"foo"},"apiVersion":"foo"}"#
    );
    Ok(())
}

#[test]
fn invalid_paths_and_conflicts() -> Result<(), Error> {
    let mut ctx = Context::new();
    let base = ctx.compile_str("base.cue", "x: 1")?;
    let value = ctx.compile_str("input.cue", "2")?;
    let conflict = ctx.fill_path(base, &[Field("x")], value)?;
    let err = ctx.export_json(conflict).expect_err("conflicting values");
    assert_eq!(err.diagnostics[0].path, "x");
    let missing = ctx.fill_path(base, &[Required("y")], value)?;
    let err = ctx
        .export_json(missing)
        .expect_err("missing required field");
    assert_eq!(err.diagnostics[0].path, "y");
    for (sel, msg) in [
        (Pattern, "cannot use pattern selector in FillPath"),
        (
            Index(u32::MAX),
            "invalid path: int label out of range (4294967295 not >=0 and <= 268435454)",
        ),
    ] {
        let err = ctx
            .fill_path(base, &[sel], value)
            .expect_err("invalid path");
        assert_eq!(err.diagnostics[0].msg, msg);
    }
    assert_eq!(ctx.export_json(base)?, r#"{"x":1}"#);
    Ok(())
}

#[test]
fn syntax_keeps_field_kinds_and_inlines_references() -> Result<(), Error> {
    let mut opts = cuecue::PrintOptions::default();
    opts.optional = true;
    opts.schema = true;
    let mut ctx = Context::new();
    let base = ctx.compile_str("base.cue", "{}")?;
    let value = ctx.compile_str("type.cue", "string")?;
    let filled = ctx.fill_path(base, &[Field("a")], value)?;
    let filled = ctx.fill_path(filled, &[Definition("b")], value)?;
    let expected = ctx.compile_str("expected.cue", "a: string, #b: string")?;
    assert_eq!(ctx.print(filled, &opts), ctx.print(expected, &opts));
    let base = ctx.compile_str("schema.cue", "#Foo: string | int")?;
    let foo = ctx.lookup(base, "#Foo").expect("#Foo");
    let filled = ctx.fill_path(base, &[Field("outer"), Field("x")], foo)?;
    let expected = ctx.compile_str("expected.cue", "#Foo: string | int, outer: x: string | int")?;
    assert_eq!(ctx.print(filled, &opts), ctx.print(expected, &opts));
    Ok(())
}

#[test]
fn fill_expression_uses_the_longest_existing_scope() -> Result<(), Error> {
    let cases: &[(&str, &[Selector<'_>], &str, &str)] = &[
        ("foo: _, x: 1", &[Field("foo")], "x", "1"),
        (
            "foo: {bar: _, x: 1}",
            &[Field("foo"), Field("bar")],
            "x",
            "1",
        ),
        ("x: 1, foo: bar: _", &[Field("foo"), Field("bar")], "x", "1"),
        (
            "foo: bar: _",
            &[Field("foo"), Field("bar")],
            r#"{x: "1", y: x}"#,
            r#"{"x":"1","y":"1"}"#,
        ),
        (
            "foo: x: 1",
            &[Field("foo"), Field("bar"), Field("baz")],
            "x",
            "1",
        ),
        ("_\n#foo: 1", &[], "#foo", "1"),
        (
            "x: 5, foo: {x: 2, bar: _}",
            &[Field("foo"), Field("bar")],
            "x + 1",
            "3",
        ),
        (
            "x: 5, foo: [{x: 2}]",
            &[Field("foo"), Index(0), Field("z")],
            "x * 3",
            "6",
        ),
        (
            "x: 5, foo: {y: 2}",
            &[Field("foo"), Field("z")],
            "x * y",
            "10",
        ),
        (
            "x: 5, foo: {y: x}",
            &[Field("foo"), Field("z")],
            "{x: 1, y: x}",
            r#"{"x":1,"y":1}"#,
        ),
    ];
    for &(source, path, expr, want) in cases {
        let mut ctx = Context::new();
        let base = ctx.compile_str("base.cue", source)?;
        let filled = ctx.fill_expr(base, path, expr)?;
        let result = ctx.lookup_path(filled, path).expect("filled value");
        assert_eq!(ctx.export_json(result)?, want, "{source} {path:?} {expr}");
    }
    Ok(())
}

#[test]
fn selector_kinds_and_shared_parents() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str(
        "test.cue",
        r#"
        #T: {a: 1}
        base: {a: {b: 1}, list: [2, ...int]}
        ref: base
        foo?: "optional"
        req!: string
        "#,
    )?;
    let parent = ctx.lookup(v, "ref.a").expect("alias");
    let child = ctx.lookup(v, "ref.a.b").expect("alias member");
    assert_eq!(ctx.parent(child), Some(parent));
    assert_eq!(ctx.path_string(child), "ref.a.b");
    let child = ctx
        .lookup_path(v, &[Field("ref"), Field("list"), Index(0)])
        .expect("list element");
    assert_eq!(ctx.path_string(child), "ref.list[0]");
    assert_eq!(ctx.export_json(child)?, "2");
    assert!(ctx.lookup_path(v, &[Definition("T"), Field("a")]).is_some());
    assert!(ctx.lookup_path(v, &[Field("foo")]).is_none());
    assert!(ctx.lookup_path(v, &[Optional("foo")]).is_some());
    assert!(ctx.lookup_path(v, &[Field("req")]).is_none());
    assert!(ctx.lookup_path(v, &[Required("req")]).is_some());
    assert!(
        ctx.lookup_path(v, &[Field("base"), Field("list"), AnyIndex])
            .is_some()
    );
    let v = ctx.compile_str("map.cue", "{[string]: int}")?;
    assert!(ctx.lookup_path(v, &[AnyString]).is_some());
    assert!(ctx.lookup_path(v, &[Optional("x")]).is_some());
    let v = ctx.compile_str("conflict.cue", "a: {x: 1, y: 1 & 2}")?;
    let x = ctx.lookup(v, "a.x").expect("valid sibling");
    assert_eq!(ctx.export_json(x)?, "1");
    Ok(())
}

#[test]
fn constrained_indices_are_fields_in_fill_path() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str("value.cue", "3")?;
    for (sel, suffix) in [
        (Selector::OptionalIndex(2), "?"),
        (Selector::RequiredIndex(2), "!"),
    ] {
        for source in ["_", "{}"] {
            let base = ctx.compile_str("base.cue", source)?;
            let out = ctx.fill_path(base, &[sel], value)?;
            assert_eq!(ctx.incomplete_kind(out), cuecue::Kind::STRUCT);
            let field = ctx.lookup_path_value(out, &[sel]);
            assert_eq!(ctx.int64(field)?, 3);
            assert!(ctx.lookup_path(out, &[Index(2)]).is_none());
        }
        for source in ["[...]", "[1]", "[1,2,3]"] {
            let base = ctx.compile_str("base.cue", source)?;
            let out = ctx.fill_path(base, &[sel], value)?;
            let err = ctx.value_err(out).expect("list/struct conflict");
            assert_eq!(
                ctx.task_error(&err).diagnostics[0].msg,
                format!(
                    "conflicting values {source} and {{2{suffix}:3}} (mismatched types list and struct)"
                )
            );
            let field = ctx.lookup_path_value(out, &[sel]);
            assert_eq!(ctx.int64(field)?, 3);
        }
    }
    Ok(())
}

#[test]
fn fill_conflicts_show_the_supplied_value() -> Result<(), Error> {
    let mut ctx = Context::new();
    let base = ctx.compile_str("base.cue", "[...]")?;
    for (src, expected) in [
        ("3", "3"),
        ("1+2", "3"),
        ("[1,2]", "[1,2]"),
        ("{a:1+2}", "{a:3}"),
        ("string | int", "string | int"),
        ("1|*2", "*2 | 1"),
        ("{a:1,b:a}", "{a:1,b:1}"),
        ("int & >0", ">0 & int"),
    ] {
        let v = ctx.compile_str("value.cue", src)?;
        for (sel, label) in [(Field("z"), "z"), (Selector::OptionalIndex(2), "2?")] {
            let out = ctx.fill_path(base, &[sel], v)?;
            let err = ctx.value_err(out).expect("list/struct conflict");
            assert_eq!(
                ctx.task_error(&err).diagnostics[0].msg,
                format!(
                    "conflicting values [...] and {{{label}:{expected}}} (mismatched types list and struct)"
                ),
                "{src}"
            );
        }
    }
    Ok(())
}
