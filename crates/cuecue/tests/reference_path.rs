//! `ReferencePath` and `LookupPath` round trips from Go CUE v0.18.0.
use cuecue::{Context, Error, Selector};

#[test]
fn absolute_paths_keep_label_kinds_and_package_scope() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str_with(
        "in.cue",
        r##"package app
        _private: {"#D": 1}
        #D: [{"0": 2}]
        i: 0
        nested: {
            values: [3]
            a: _private["#D"]
            b: #D[i]["0"]
            c: values[0]
        }
    "##,
        cuecue::CompileOptions::default(),
    )?;
    for (field, selectors, n) in [
        (
            "nested.a",
            vec![Selector::Hidden("_private", ":app"), Selector::Field("#D")],
            1,
        ),
        (
            "nested.b",
            vec![
                Selector::Definition("#D"),
                Selector::Index(0),
                Selector::Field("0"),
            ],
            2,
        ),
        (
            "nested.c",
            vec![
                Selector::Field("nested"),
                Selector::Field("values"),
                Selector::Index(0),
            ],
            3,
        ),
    ] {
        let v = ctx.lookup(root, field).expect("reference");
        let (base, path) = ctx.reference_path(v).expect("absolute path");
        assert_eq!(base, root);
        assert_eq!(path.selectors(), selectors);
        let target = ctx.lookup_path(base, &path.selectors()).expect("target");
        assert_eq!(ctx.int64(target)?, n);
        let data = ctx.eval(v);
        assert!(ctx.reference_path(data).is_none());
    }
    Ok(())
}

#[test]
fn imported_references_keep_the_original_package_instance() -> Result<(), Error> {
    let mut fs = cuecue_load::MemFs::new();
    fs.insert(
        "cue.mod/module.cue",
        "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"",
    );
    fs.insert(
        "root.cue",
        "package app\nimport \"example.org/app/lib\"\nx: lib.#D[0][\"a.b\"]",
    );
    let mut ctx = Context::new();
    let mut refs = Vec::new();
    for n in [1, 2] {
        fs.insert(
            "lib/lib.cue",
            format!("package lib\n#D: [{{\"a.b\": {n}}}]"),
        );
        let app = ctx.load(&fs, "", &[".".into()])?[0];
        let x = ctx.lookup(app, "x").expect("import reference");
        refs.push((ctx.reference_path(x).expect("library root"), n));
    }
    for ((root, path), n) in refs {
        assert_eq!(
            path.selectors(),
            [
                Selector::Definition("#D"),
                Selector::Index(0),
                Selector::Field("a.b")
            ]
        );
        let target = ctx.lookup_path(root, &path.selectors()).expect("target");
        assert_eq!(ctx.int64(target)?, n);
    }
    Ok(())
}

#[test]
fn references_follow_dynamic_labels_and_default_subsumption() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (source, name) in [
        (r#"("\(y)")~(X): 1, x: X, y: "foo""#, "foo"),
        ("x: *1 | a, a: int", "a"),
        ("if true { x: a, a: 1 }", "a"),
    ] {
        let root = ctx.compile_str("in.cue", source)?;
        let x = ctx.lookup(root, "x").expect("x");
        let (base, path) = ctx.reference_path(x).expect(source);
        assert_eq!(base, root);
        assert_eq!(path.selectors(), [Selector::Field(name)]);
        let target = ctx.lookup_path(base, &path.selectors()).expect("target");
        assert!(ctx.reference_path(target).is_none());
    }
    Ok(())
}

#[test]
fn selector_operand_links_to_its_lexical_scope() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a: 1, b: a, nested: {a: 2, b: a}")?;
    for (field, n) in [("b", 1), ("nested.b", 2)] {
        let v = ctx.lookup(root, field).expect("reference");
        let (op, args) = ctx.expr(v);
        assert_eq!(op, cuecue::Op::Selector);
        let link = args[0];
        assert_eq!(ctx.path(link), ctx.path(v));
        let (base, path) = ctx.reference_path(link).expect("scope link");
        assert_eq!(base, root);
        let scope = ctx.lookup_path(base, &path.selectors()).expect("scope");
        assert_eq!(ctx.dereference(link), Some(scope));
        let a = ctx.lookup(link, "a").expect("visible field");
        assert_eq!(ctx.int64(a)?, n);
    }
    let a = ctx.lookup(root, "a").expect("a");
    let filled = ctx.fill_path(root, &[Selector::Field("c")], a)?;
    let c = ctx.lookup(filled, "c").expect("c");
    assert!(ctx.reference_path(c).is_none());
    Ok(())
}
