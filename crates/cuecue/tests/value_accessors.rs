//! Direct equivalents of Go CUE v0.18's Value.List, Bool, String and Bytes.
use cuecue::{Context, Error};

#[test]
fn list_entries_keep_the_path_used_to_reach_the_list() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "list.cue",
        "base: {items: [[true]], open: [true,...bool], choice: *[true] | [false]}\nalias: base",
    )?;
    for name in ["base", "alias"] {
        for field in ["items", "open", "choice"] {
            let path = format!("{name}.{field}");
            let list = ctx.lookup(root, &path).expect("list");
            let entries = ctx.value_list(list).expect("list elements");
            assert_eq!(entries.len(), 1);
            let mut item = entries[0];
            assert_eq!(ctx.path_string(item), format!("{path}[0]"));
            if field == "items" {
                item = ctx.value_list(item).expect("nested list")[0];
                assert_eq!(ctx.path_string(item), format!("{path}[0][0]"));
            }
            assert!(ctx.value_bool(item).expect("boolean"));
        }
    }
    let open = ctx.lookup(root, "alias.open").expect("open list");
    let item = ctx.value_list(open).expect("elements")[0];
    let err = ctx.value_string(item).expect_err("wrong type");
    let err = ctx.task_error(&err);
    assert_eq!(err.diagnostics[0].path, "alias.open.0");
    assert_eq!(
        err.diagnostics[0].msg,
        "cannot use value true (type bool) as string"
    );
    Ok(())
}

#[test]
fn scalar_accessors_select_defaults_and_keep_raw_bytes() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "scalar.cue",
        r#"
flag: *false | true
text: *"é" | string
raw: *'\xffa' | bytes
"#,
    )?;
    let flag = ctx.lookup(root, "flag").expect("flag");
    assert!(!ctx.value_bool(flag).expect("false default"));
    let text = ctx.lookup(root, "text").expect("text");
    assert_eq!(ctx.value_string(text).expect("string"), "é");
    assert_eq!(ctx.value_bytes(text).expect("UTF-8"), "é".as_bytes());
    let raw = ctx.lookup(root, "raw").expect("raw");
    assert_eq!(ctx.value_bytes(raw).expect("bytes"), [0xff, b'a']);
    for v in [text, raw] {
        use std::io::Read;
        let mut reader = ctx.value_reader(v).expect("reader");
        let mut buf = [0; 1];
        reader.read_exact(&mut buf).expect("first byte");
        let fresh = ctx.value_reader(v).expect("new reader");
        assert_eq!(fresh.position(), 0);
        assert_eq!(fresh.get_ref()[0], buf[0]);
        assert_eq!(fresh.into_inner(), ctx.value_bytes(v).expect("bytes"));
        assert_eq!(reader.position(), 1);
    }
    let err = ctx.value_string(raw).expect_err("bytes are not a string");
    let err = ctx.task_error(&err);
    assert_eq!(err.diagnostics[0].path, "raw");
    assert_eq!(
        err.diagnostics[0].msg,
        r"cannot use value '\xffa' (type bytes) as string"
    );
    Ok(())
}

#[test]
fn accessors_report_incomplete_values_and_type_errors_separately() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "types.cue",
        "base: {items: [int] | [string], flag: bool, text: string, raw: bytes, n: 1}\nalias: base",
    )?;
    let items = ctx.lookup(root, "alias.items").expect("items");
    let flag = ctx.lookup(root, "alias.flag").expect("flag");
    let text = ctx.lookup(root, "alias.text").expect("text");
    let raw = ctx.lookup(root, "alias.raw").expect("raw");
    let n = ctx.lookup(root, "alias.n").expect("integer");
    for (err, path, kind) in [
        (
            ctx.value_list(items).expect_err("ambiguous"),
            "alias.items",
            "list",
        ),
        (
            ctx.value_bool(flag).expect_err("incomplete"),
            "alias.flag",
            "bool",
        ),
        (
            ctx.value_string(text).expect_err("incomplete"),
            "alias.text",
            "string",
        ),
        (
            ctx.value_bytes(raw).expect_err("incomplete"),
            "alias.raw",
            "bytes",
        ),
    ] {
        let err = ctx.task_error(&err);
        assert!(err.is_incomplete());
        assert_eq!(err.diagnostics[0].path, path);
        assert_eq!(err.diagnostics[0].msg, format!("non-concrete value {kind}"));
    }
    for (err, kind) in [
        (ctx.value_list(n).expect_err("integer"), "list"),
        (ctx.value_bool(n).expect_err("integer"), "bool"),
        (ctx.value_string(n).expect_err("integer"), "string"),
        (ctx.value_bytes(n).expect_err("integer"), "(string|bytes)"),
    ] {
        let err = ctx.task_error(&err);
        assert!(!err.is_incomplete());
        assert_eq!(err.diagnostics[0].path, "alias.n");
        assert_eq!(
            err.diagnostics[0].msg,
            format!("cannot use value 1 (type int) as {kind}")
        );
    }
    Ok(())
}

#[test]
fn explicit_errors_use_the_path_of_the_value_being_read() -> Result<(), Error> {
    for (input, err_path, accessor_path) in [
        ("x: _|_", "x", "x"),
        ("x: [1, _|_]", "x", "x"),
        ("x: {a: _|_}", "x", "x"),
        ("x: a\na: b\nb: [_|_]", "x", "b"),
        ("x: [{a: 1 & 2}]", "x.0.a", "x.0.a"),
        ("x: a\na: [1 & 2]", "a.0", "a.0"),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("error.cue", input)?;
        let x = ctx.lookup(root, "x").expect("field x");
        let err = ctx.value_err(x).expect("error");
        assert_eq!(
            ctx.task_error(&err).diagnostics[0].path,
            err_path,
            "{input}"
        );
        for err in [
            ctx.value_list(x).expect_err("invalid list"),
            ctx.value_bool(x).expect_err("invalid bool"),
        ] {
            assert_eq!(
                ctx.task_error(&err).diagnostics[0].path,
                accessor_path,
                "{input}"
            );
        }
    }
    Ok(())
}

#[test]
fn list_access_resolves_a_direct_alias_before_selecting_defaults() -> Result<(), Error> {
    for input in ["[true]", "[true,...bool]", "*[true] | [false]"] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("alias.cue", &format!("x: a\na: {input}"))?;
        let x = ctx.lookup(root, "x").expect("field x");
        let item = ctx.value_list(x).expect("list")[0];
        assert_eq!(ctx.path_string(item), "a[0]", "{input}");
        assert!(ctx.value_bool(item).expect("true"));
        let err = ctx.value_bool(x).expect_err("list");
        assert_eq!(ctx.task_error(&err).diagnostics[0].path, "a", "{input}");
    }
    Ok(())
}
