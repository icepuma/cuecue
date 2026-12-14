use cuecue::{CompileOptions, Context, Error, Selector};

#[test]
fn scoped_files_bind_ancestor_fields_without_merging() -> Result<(), Error> {
    let mut ctx = Context::new();
    let scope = ctx.compile_str("scope.cue", "x:41,nested:{b:2},a:1,_h:7,#D:42")?;
    let nested = ctx.lookup(scope, "nested").expect("nested scope");
    for parent in [scope, nested] {
        let options = CompileOptions {
            scope: Some(parent),
            ..CompileOptions::default()
        };
        for (src, want) in [
            ("answer:x+1", r#"{"answer":42}"#),
            ("x:1,answer:x+1", r#"{"x":1,"answer":2}"#),
            ("answer:_h", r#"{"answer":7}"#),
            ("#Z:#D,answer:#Z", r#"{"answer":42}"#),
            ("nested:{x:1,v:x}", r#"{"nested":{"x":1,"v":1}}"#),
            ("v:nested.b", r#"{"v":2}"#),
            ("v:len([1,2])", r#"{"v":2}"#),
        ] {
            let v = ctx.compile_str_with("file.cue", src, options)?;
            assert_eq!(ctx.export_json(v)?, want, "{src}");
        }
    }
    let opts = CompileOptions {
        scope: Some(nested),
        ..CompileOptions::default()
    };
    let v = ctx.compile_str_with("file.cue", "result:a+b", opts)?;
    assert_eq!(ctx.export_json(v)?, r#"{"result":3}"#);
    Ok(())
}

#[test]
fn builtin_inference_is_opt_in_and_respects_shadowing() -> Result<(), Error> {
    let mut ctx = Context::new();
    let src = r#"v:strings.ToUpper("abc")"#;
    let err = ctx
        .compile_str_with("source.cue", src, CompileOptions::default())
        .expect_err("missing import");
    assert_eq!(err.diagnostics[0].msg, r#"reference "strings" not found"#);
    assert_eq!(err.diagnostics[0].positions, ["source.cue:1:3"]);
    let opts = CompileOptions {
        infer_builtins: true,
        ..CompileOptions::default()
    };
    let v = ctx.compile_str_with("source.cue", src, opts)?;
    assert_eq!(ctx.export_json(v)?, r#"{"v":"ABC"}"#);
    let parent = ctx.compile_str("parent.cue", "strings:{v:1}")?;
    let opts = CompileOptions {
        scope: Some(parent),
        ..opts
    };
    let v = ctx.compile_str_with("file.cue", "a:strings.v", opts)?;
    assert_eq!(ctx.export_json(v)?, r#"{"a":1}"#);
    let v = ctx.compile_str_with("file.cue", "strings:{v:2},a:strings.v", opts)?;
    assert_eq!(ctx.export_json(v)?, r#"{"strings":{"v":2},"a":2}"#);
    Ok(())
}

#[test]
fn escaped_builtin_import_path() -> Result<(), Error> {
    let mut ctx = Context::new();
    let src = r#"import "str\u0069ngs"
v:strings.ToUpper("abc")"#;
    let v = ctx.compile_str_with("file.cue", src, CompileOptions::default())?;
    assert_eq!(ctx.export_json(v)?, r#"{"v":"ABC"}"#);
    Ok(())
}

#[test]
fn import_path_sets_hidden_field_identity() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (prefix, default) in [("", "_"), ("package _\n", "_"), ("package b\n", ":b")] {
        for import_path in ["", "b", "m.test/f", "m.test/f:q"] {
            let opts = CompileOptions {
                import_path,
                ..CompileOptions::default()
            };
            let root = ctx.compile_str_with("file.cue", &format!("{prefix}_h:1"), opts)?;
            let id = if import_path.is_empty() {
                default
            } else {
                import_path
            };
            let v = ctx
                .lookup_path(root, &[Selector::Hidden("_h", id)])
                .expect("hidden field");
            assert_eq!(ctx.int64(v)?, 1);
            assert_eq!(ctx.path(v), [Selector::Hidden("_h", id)]);
        }
    }
    Ok(())
}

#[test]
fn byte_is_not_a_predeclared_range() {
    let mut ctx = Context::new();
    let err = ctx
        .compile_str("in.cue", "out: byte")
        .expect_err("undefined identifier");
    assert_eq!(err.diagnostics[0].msg, r#"reference "byte" not found"#);
    assert_eq!(err.diagnostics[0].path, "out");
}
