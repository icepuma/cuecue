//! Go CUE's `cue/types_test.go`, `TestLen` and `TestLenOpenLists`.
use cuecue::{Context, Error, PrintOptions};

#[test]
fn lengths_and_shared_values() -> Result<(), Error> {
    for (input, expected) in [
        ("[1, 3]", 2),
        ("[1, 3, ..._|_]", 2),
        ("[1, ...int] & [1, 2]", 2),
        ("[for i in [1, 2, 3] { i }]", 3),
        ("[]", 0),
        (r#""foo""#, 3),
        ("'foo'", 3),
        ("'é🦀'", 6),
        (r#""é🦀""#, 2),
        ("''", 0),
        ("b\nb: \"foo\"", 3),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("len.cue", &format!("a: {input}"))?;
        let a = ctx.lookup(root, "a").expect("field a");
        let length = ctx.len(a);
        assert_eq!(ctx.int64(length)?, expected, "{input}");
        assert_eq!(ctx.path_string(length), "a");
    }
    Ok(())
}

#[test]
fn open_lengths_are_integer_constraints() -> Result<(), Error> {
    for input in ["[1, 3, ...]", "[1, 3, ...int]"] {
        let mut ctx = Context::new();
        let root = ctx.compile_str(
            "len.cue",
            &format!("a: {input}\nn0: 1\nn1: 2\nn2: 2.5\nn3: 3"),
        )?;
        let a = ctx.lookup(root, "a").expect("field a");
        let length = ctx.len(a);
        assert_eq!(
            ctx.print(length, &PrintOptions::default()).trim(),
            "int & >=2"
        );
        for (i, accepted) in [false, true, false, true].into_iter().enumerate() {
            let n = ctx.lookup(root, &format!("n{i}")).expect("number");
            let result = ctx.unify(&[length, n]);
            assert_eq!(ctx.validate(result, true).is_ok(), accepted, "{input} n{i}");
        }
    }
    Ok(())
}

#[test]
fn open_lists_experiment() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "len.cue",
        "@experiment(openlists)\na: [1, 2]\nb: [1, 2, ...]\nc: [1, 2, ..._|_]",
    )?;
    for (field, expected) in [("a", "2"), ("b", "int & >=2"), ("c", "2")] {
        let value = ctx.lookup(root, field).expect("list");
        let length = ctx.len(value);
        assert_eq!(
            ctx.print(length, &PrintOptions::default()).trim(),
            expected,
            "{field}"
        );
    }
    Ok(())
}

#[test]
fn unsupported_values_keep_the_input_path() -> Result<(), Error> {
    for (input, kind) in [
        ("3", "int"),
        ("{x:1}", "struct"),
        ("string", "_|_"),
        ("*\"foo\" | \"bar\"", "_|_"),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("len.cue", &format!("a: {input}"))?;
        let a = ctx.lookup(root, "a").expect("field a");
        let length = ctx.len(a);
        let err = ctx.value_err(length).expect("unsupported type");
        let diag = &ctx.task_error(&err).diagnostics[0];
        assert_eq!(diag.path, "a");
        assert_eq!(diag.msg, format!("len not supported for type {kind}"));
        if input == "3" {
            assert_eq!(diag.positions, ["./len.cue:1:4"]);
        }
    }
    Ok(())
}
