//! Compact diagnostics for shared fields in ambiguous values.
use cuecue::{Context, Error};

#[test]
fn shared_composites_print_the_target_path() -> Result<(), Error> {
    for (value, printed) in [
        ("{}", "value at path 'a'"),
        ("[]", "value at path 'a'"),
        ("{...}", "value at path 'a'"),
        ("[...]", "value at path 'a'"),
        ("{field:1}", "~(a)"),
        ("[1]", "~(a)"),
        ("1", "1"),
    ] {
        let mut ctx = Context::new();
        let source = format!("a: {value}\nb: {{x:a,k:1}} | {{x:a,k:2}}");
        let root = ctx.compile_str("in.cue", &source)?;
        let err = ctx.export_json(root).expect_err("ambiguous b");
        assert_eq!(err.diagnostics.len(), 1, "{source}: {err}");
        assert_eq!(err.diagnostics[0].path, "b");
        assert_eq!(
            err.diagnostics[0].msg,
            format!("incomplete value {{x:{printed},k:1}} | {{x:{printed},k:2}}"),
            "{source}"
        );
    }
    Ok(())
}

#[test]
fn sibling_alternatives_keep_the_shared_field_path() -> Result<(), Error> {
    let source = "x: *{a:{}} | {a:{f:1}}\nx: y.a\ny: {a:{e:1}} | {a:{e:2}}\ny: k: x.a";
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", source)?;
    let err = ctx.export_json(root).expect_err("ambiguous y");
    assert_eq!(err.diagnostics.len(), 1, "{err}");
    assert_eq!(err.diagnostics[0].path, "y");
    assert_eq!(
        err.diagnostics[0].msg,
        "incomplete value {k:value at path 'x.a',a:{e:1}} | {k:value at path 'x.a',a:{e:2}}"
    );
    Ok(())
}
