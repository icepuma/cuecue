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
