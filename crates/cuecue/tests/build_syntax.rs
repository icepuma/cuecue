use cuecue::{
    CompileOptions, Context, Error, Selector, SourceNode,
    syntax::{Decl, FileId, parse_expr, parse_file},
};

#[test]
fn parsed_files_keep_package_source_and_options() -> Result<(), Error> {
    let mut ctx = Context::new();
    let scope = ctx.compile_str("base.cue", "a: 40")?;
    let src = "package p\nimport \"strings\"\nx: a + 2\ny: strings.ToUpper(\"ok\")\n_h: 5";
    let opts = CompileOptions {
        scope: Some(scope),
        import_path: "m.test/lib:q",
        infer_builtins: false,
    };
    let root = ctx.build_file("lib.cue", src, parse_file(src, FileId(99)), opts)?;
    assert_eq!(ctx.export_json(root)?, r#"{"x":42,"y":"OK"}"#);
    let inst = ctx.build_instance(root).expect("parsed package");
    assert_eq!(inst.id, "m.test/lib:q");
    assert_eq!(inst.package, "q");
    let field = ctx
        .lookup_path(root, &[Selector::Hidden("_h", "m.test/lib:q")])
        .expect("hidden field");
    let source = ctx.source(field).expect("hidden field syntax");
    assert_eq!(source.filename, "lib.cue");
    assert_eq!(source.text(), "_h: 5");
    Ok(())
}

#[test]
fn expressions_resolve_against_the_explicit_scope() -> Result<(), Error> {
    let mut ctx = Context::new();
    let scope = ctx.compile_str_with(
        "base.cue",
        "package base\na:3\n_h:4",
        CompileOptions::default(),
    )?;
    let opts = CompileOptions {
        scope: Some(scope),
        import_path: "m.test/app",
        infer_builtins: true,
    };
    for (src, want) in [
        ("a+1", "4"),
        ("a", "3"),
        ("strings.ToUpper(\"abc\")", "\"ABC\""),
        ("{_h:5,b:_h}", "{\"b\":5}"),
        ("[1,2]", "[1,2]"),
    ] {
        let v = ctx.build_expr("ex.cue", src, parse_expr(src, FileId(91)), opts)?;
        assert_eq!(ctx.export_json(v)?, want);
        assert!(ctx.build_instance(v).is_none());
        let source = ctx.source(v).expect("expression syntax");
        if src == "a" {
            assert_eq!(source.text(), "a:3");
            assert_eq!(ctx.path_string(v), "a");
        } else {
            assert_eq!(source.text(), src);
            assert!(matches!(source.node, SourceNode::Expression(_)));
        }
    }
    for (src, options) in [
        ("_h", opts),
        ("strings.ToUpper(\"abc\")", CompileOptions::default()),
    ] {
        let err = ctx
            .build_expr("ex.cue", src, parse_expr(src, FileId(91)), options)
            .expect_err("invalid input");
        assert_eq!(err.diagnostics[0].positions, ["ex.cue:1:1"]);
        assert!(err.diagnostics[0].msg.contains("not found"));
    }
    Ok(())
}

#[test]
fn selected_expression_keeps_its_original_offset() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let src = "package p\nanswer: 40 + 2\nbad: missing";
    for i in [0, 1] {
        let ast = parse_file(src, FileId(27)).ast;
        let Decl::Field(f) = ast[ast.file.decls][i] else {
            return Err("expected field declaration".into());
        };
        let result = ctx.build_expr_node("input.cue", src, ast, f.value, CompileOptions::default());
        if i == 0 {
            let v = result?;
            assert_eq!(ctx.int64(v)?, 42);
            let source = ctx.source(v).expect("expression syntax");
            assert_eq!(source.node, SourceNode::Expression(f.value));
            assert_eq!(source.text(), "40 + 2");
        } else {
            assert_eq!(
                result.expect_err("unbound name").diagnostics[0].positions,
                ["input.cue:3:6"]
            );
        }
    }
    Ok(())
}

#[test]
fn byte_source_reports_original_columns_and_all_lines() -> Result<(), Error> {
    let mut ctx = Context::new();
    let opts = CompileOptions::default();
    let v = ctx.compile_bytes("in.cue", b"\xef\xbb\xbfa: 2", opts)?;
    assert_eq!(ctx.export_json(v)?, r#"{"a":2}"#);
    for (src, want) in [
        (
            b"\xff\xfe\0".as_slice(),
            vec![("illegal UTF-8 encoding (got UTF-16)", "in.cue:1:1")],
        ),
        (
            b"//x\na: \"\xc3\xa9\x80\"",
            vec![("illegal UTF-8 encoding", "in.cue:2:7")],
        ),
        (
            b"a: \x80\nb: \xff",
            vec![
                ("illegal UTF-8 encoding", "in.cue:1:4"),
                ("illegal UTF-8 encoding", "in.cue:2:4"),
            ],
        ),
        (
            b"a: )\nb: \xff",
            vec![
                ("expected operand, found ')'", "in.cue:1:4"),
                ("illegal UTF-8 encoding", "in.cue:2:4"),
            ],
        ),
        (b"a: \0", vec![("illegal character NUL", "in.cue:1:4")]),
    ] {
        let err = ctx
            .compile_bytes("in.cue", src, opts)
            .expect_err("invalid input");
        let got: Vec<_> = err
            .diagnostics
            .iter()
            .map(|d| (d.msg.as_str(), d.positions[0].as_str()))
            .collect();
        assert_eq!(got, want);
    }
    Ok(())
}

#[test]
fn missing_external_import_reports_each_reference() {
    let mut ctx = Context::new();
    let src = "import x \"foo.bar/mod\"\na:x.X,b:x.Y";
    let err = ctx
        .build_file(
            "in.cue",
            src,
            parse_file(src, FileId(42)),
            CompileOptions::default(),
        )
        .expect_err("invalid input");
    assert_eq!(
        format!("{err}\n"),
        "package \"foo.bar/mod\" imported but not defined in :\n    in.cue:1:8\na: import \"foo.bar/mod\" not found:\n    in.cue:2:3\nb: import \"foo.bar/mod\" not found:\n    in.cue:2:9\n"
    );
}
