//! Diagnostic paths from `cue/testdata/definitions/root8.txtar` and `cue/testdata/eval/embed.txtar`.
use cuecue::{Context, Error};

#[test]
fn rejected_field_does_not_hide_a_reader_error() -> Result<(), Error> {
    for (expr, path, message) in [
        ("a.n", "x.p.a.n", "field not allowed"),
        (r#"a["n"]"#, "x.p.a.n", "field not allowed"),
        ("{q:a.n}", "x.p.a.n", "field not allowed"),
        (
            "{(a.n):1}",
            "x.p.a.n",
            "invalid dynamic field key: field not allowed",
        ),
        (
            r#""\(a.n)""#,
            "x.p.a.n",
            "invalid interpolation: field not allowed",
        ),
        ("1 & 2", "x.p.b", "conflicting values 2 and 1"),
    ] {
        let src = format!(r#"#D: {{}}, x: #D & {{p:{{a:{{n:"x"}}, b: {expr}}}}}"#);
        let mut ctx = Context::new();
        let value = ctx.compile_str("in.cue", &src)?;
        let errors = ctx
            .export_json(value)
            .expect_err("closed field")
            .diagnostics;
        assert_eq!(errors.len(), 2, "{src}: {errors:?}");
        assert_eq!(errors[0].path, "x.p.a");
        assert_eq!(errors[0].msg, "field not allowed");
        assert_eq!(errors[0].positions, ["./in.cue:1:21"]);
        assert_eq!(errors[1].path, path, "{src}");
        assert_eq!(errors[1].msg, message, "{src}");
        if expr.starts_with('"') {
            assert_eq!(errors[1].positions, ["./in.cue:1:35", "./in.cue:1:24"]);
        }
    }
    Ok(())
}

#[test]
fn rejected_parent_still_replaces_plain_field_errors() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str("in.cue", r#"#D: {}, x: #D & {p:{a:{n:"x"}, b:{q:0}}}"#)?;
    let errors = ctx
        .export_json(value)
        .expect_err("closed field")
        .diagnostics;
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].path, "x.p");
    assert_eq!(errors[0].msg, "field not allowed");
    Ok(())
}
