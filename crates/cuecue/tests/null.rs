use cuecue::{Context, Error};

#[test]
fn null_defaults_and_diagnostics() -> Result<(), Error> {
    let mut ctx = Context::new();
    for input in ["null", "*null | 1"] {
        let v = ctx.compile_str("test.cue", input)?;
        assert!(ctx.is_null(v), "{input}");
        ctx.value_null(v).map_err(|e| ctx.task_error(&e))?;
    }
    for (input, message) in [
        ("null | *1", "cannot use value 1 (type int) as null"),
        ("null | string", "non-concrete value (null|string)"),
        ("_", "non-concrete value _"),
        ("string", "cannot use value string (type string) as null"),
        ("1", "cannot use value 1 (type int) as null"),
        ("false", "cannot use value false (type bool) as null"),
        (
            "null & 1",
            "conflicting values null and 1 (mismatched types null and int)",
        ),
        ("[null]", "cannot use value [null] (type list) as null"),
        ("{}", "cannot use value {} (type struct) as null"),
        ("_|_", "explicit error (_|_ literal) in source"),
    ] {
        let v = ctx.compile_str("test.cue", input)?;
        assert!(!ctx.is_null(v), "{input}");
        let e = ctx.value_null(v).expect_err(input);
        let err = ctx.task_error(&e);
        assert_eq!(err.diagnostics[0].msg, message, "{input}");
        assert_eq!(
            err.is_incomplete(),
            message.starts_with("non-concrete"),
            "{input}"
        );
    }
    Ok(())
}
