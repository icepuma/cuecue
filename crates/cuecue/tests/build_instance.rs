use cuecue::{CompileOptions, Context, Error, Selector};

#[test]
fn standalone_instances_keep_the_compiled_source_and_scope() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (src, import_path, id, package) in [
        ("1", "", "_", "_"),
        ("[1]", "", "_", "_"),
        ("package _\nx:1", "", "_", "_"),
        ("package b\nx:1", "", ":b", "b"),
        ("package b\nx:1", "other", "other", "other"),
        (
            "x:1",
            "example.org/lib@v0:alt",
            "example.org/lib@v0:alt",
            "alt",
        ),
        ("x:1", "example.org/lib@v1", "example.org/lib@v1", "lib"),
        ("x:1, x:2", "", "_", "_"),
    ] {
        let root = ctx.compile_str_with(
            "a/b.cue",
            src,
            CompileOptions {
                import_path,
                ..CompileOptions::default()
            },
        )?;
        let inst = ctx.build_instance(root).expect("file root");
        assert_eq!(inst.id, id);
        assert_eq!(inst.package, package);
        assert_eq!(inst.import_path, import_path);
        assert_eq!(inst.dir, "a/b.cue");
        assert_eq!(inst.files[0].src, src);
        assert_eq!(inst.files[0].path, "a/b.cue");
        let evaluated = ctx.eval(root);
        assert!(ctx.build_instance(evaluated).is_none());
    }
    Ok(())
}

#[test]
fn only_registered_roots_have_instances() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("a.cue", "package app\nx:1, y:x")?;
    let x = ctx.lookup(root, "x").expect("x");
    let y = ctx.lookup(root, "y").expect("y");
    let (base, _) = ctx.reference_path(y).expect("local reference");
    let zero = ctx.unify(&[]);
    for v in [
        root,
        base,
        ctx.unify(&[root, root]),
        ctx.unify(&[zero, root]),
    ] {
        assert_eq!(ctx.build_instance(v).expect("package").id, ":app");
    }
    for v in [
        zero,
        x,
        y,
        ctx.compile_expr(root, "x+1")?,
        ctx.new_list(&[x]),
        ctx.fill_path(root, &[Selector::Field("z")], x)?,
    ] {
        assert!(ctx.build_instance(v).is_none(), "{v:?}");
    }
    Ok(())
}

#[test]
fn builtin_reference_returns_the_builtin_instance() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("a.cue", "import \"strings\"\nx: strings.ToUpper")?;
    let x = ctx.lookup(root, "x").expect("builtin");
    let (base, _) = ctx.reference_path(x).expect("builtin package");
    let inst = ctx.build_instance(base).expect("strings instance");
    assert_eq!(inst.id, "strings");
    assert_eq!(inst.package, "strings");
    assert!(inst.files.is_empty());
    assert!(ctx.build_instance(x).is_none());
    Ok(())
}

#[test]
fn build_options_bind_names_without_merging_scope() -> Result<(), Error> {
    let mut ctx = Context::new();
    let outer = ctx.compile_str("scope.cue", "outer:4, local:{x:3}")?;
    let local = ctx.lookup(outer, "local").expect("local");
    let text = "package src\n_hidden:x+outer\ny:strings.ToUpper(\"hi\")\nz:_hidden";
    let parsed = cuecue::syntax::parse_file(text, cuecue::syntax::FileId(0));
    let instance = cuecue::Instance::from_parsed("x.cue".into(), text.into(), parsed, "base");
    let root = ctx.build_with_options(
        &instance,
        CompileOptions {
            scope: Some(local),
            import_path: "example.org/mod:alt",
            infer_builtins: true,
        },
    )?;
    assert_eq!(ctx.export_json(root)?, r#"{"y":"HI","z":7}"#);
    let built = ctx.build_instance(root).expect("instance");
    assert_eq!(built.package, "alt");
    assert_eq!(built.import_path, "example.org/mod:alt");
    assert_eq!(built.id, built.import_path);
    assert_eq!(instance.import_path, "base");
    Ok(())
}

#[test]
fn import_cache_separates_build_scopes_and_builtin_inference() -> Result<(), Error> {
    let mut fs = cuecue::MemFs::new();
    fs.insert(
        "cue.mod/module.cue",
        "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"",
    );
    fs.insert(
        "root.cue",
        "package app\nimport \"example.org/app/dep\"\nvalue: dep.result",
    );
    fs.insert("dep/dep.cue", "package dep\nresult: strings.ToUpper(input)");
    let instances = cuecue::Loader::new(&fs, "")
        .load(&[".".into()])
        .expect("module");
    let inst = &instances[0];
    let mut ctx = Context::new();
    let a = ctx.compile_str("a.cue", r#"input: "one""#)?;
    let b = ctx.compile_str("b.cue", r#"input: "two""#)?;
    let options = CompileOptions {
        scope: Some(a),
        import_path: "other.org/name:alt",
        infer_builtins: true,
    };
    let first = ctx.build_with_options(inst, options)?;
    let second = ctx.build_with_options(
        inst,
        CompileOptions {
            scope: Some(b),
            ..options
        },
    )?;
    assert_eq!(ctx.export_json(first)?, r#"{"value":"ONE"}"#);
    assert_eq!(ctx.export_json(second)?, r#"{"value":"TWO"}"#);
    let built = ctx.build_instance(first).expect("module root");
    assert_eq!(built.id, inst.id);
    assert_eq!(built.import_path, "other.org/name:alt");
    let other_path = "example.com/test:dep";
    let third = ctx.build_with_options(
        inst,
        CompileOptions {
            import_path: other_path,
            ..options
        },
    )?;
    for (v, path) in [(first, options.import_path), (third, other_path)] {
        let field = ctx.lookup(v, "value").expect("value");
        let (root, _) = ctx.reference_path(field).expect("dep.result");
        assert_eq!(ctx.build_instance(root).expect("import").import_path, path);
    }
    assert!(
        ctx.build_with_options(
            inst,
            CompileOptions {
                infer_builtins: false,
                ..options
            }
        )
        .is_err()
    );
    Ok(())
}
