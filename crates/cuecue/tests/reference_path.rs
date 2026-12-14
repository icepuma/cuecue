//! `ReferencePath` and `LookupPath` round trips from Go CUE v0.18.0.
use cuecue::{Context, Error, Kind, Selector};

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
        let inst = ctx.build_instance(root).expect("imported package");
        assert_eq!(inst.package, "lib");
        assert_eq!(
            inst.files[0].src,
            format!(
                r#"package lib
#D: [{{"a.b": {n}}}]"#
            )
        );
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

#[test]
fn reference_through_an_embedded_import_uses_the_library_root() -> Result<(), Error> {
    // Go TestReferencePathEmbeddedImport, issue 4436.
    let mut fs = cuecue_load::MemFs::new();
    fs.insert(
        "cue.mod/module.cue",
        r#"module: "example.com"
language: version: "v0.17.0""#,
    );
    fs.insert(
        "lib/lib.cue",
        "package lib\n#Inner: X: int\n#Outer: Inner: #Inner",
    );
    fs.insert(
        "leaf/leaf.cue",
        r#"package leaf
import "example.com/lib"
#MyLeaf: { lib.#Outer, Extra: string }
"#,
    );
    let mut ctx = Context::new();
    let leaf = ctx.load(&fs, "", &["./leaf".into()])?[0];
    let inner = ctx.lookup(leaf, "#MyLeaf.Inner").expect("embedded field");
    let (library, path) = ctx.reference_path(inner).expect("reference to #Inner");
    assert_ne!(library, leaf);
    assert_eq!(ctx.build_instance(library).expect("library").package, "lib");
    assert!(ctx.build_instance(inner).is_none());
    assert_eq!(path.selectors(), [Selector::Definition("#Inner")]);
    let target = ctx
        .lookup_path(library, &path.selectors())
        .expect("library definition");
    assert_eq!(ctx.dereference(inner), Some(target));
    Ok(())
}

#[test]
fn invalid_reference_indices_keep_the_root_and_all_errors() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (index, message) in [
        ("1.5", "invalid number: 1.5: has fractional part"),
        ("i", "invalid number: 1.50: has fractional part"),
        ("-1", "int label out of range (-1 not >=0 and <= 268435454)"),
        (
            "268435455",
            "int label out of range (268435455 not >=0 and <= 268435454)",
        ),
        ("1e30", "invalid number: 1E+30: greater than max int64"),
        ("-1e30", "invalid number: -1E+30: less than min int64"),
        ("*1 | 2", "dynamic selector"),
        ("true", "dynamic selector"),
        ("int", "dynamic selector"),
    ] {
        let root = ctx.compile_str("in.cue", &format!("i: 1.50, l: [1,2], x: l[{index}]"))?;
        let x = ctx.lookup(root, "x").expect("x");
        let (base, path) = ctx.reference_path(x).expect(index);
        assert_eq!(base, root);
        assert_eq!(path.to_string(), "_|_");
        assert_eq!(path.error().expect("invalid index").to_string(), message);
        assert!(ctx.lookup_path(base, &path.selectors()).is_none());
    }
    let root = ctx.compile_str("in.cue", "l: [1,2], x: l[1.0], y: l[1.5][0.5]")?;
    let x = ctx.lookup(root, "x").expect("x");
    assert_eq!(
        ctx.reference_path(x).expect("integer").1.to_string(),
        "l[1]"
    );
    let y = ctx.lookup(root, "y").expect("y");
    let (_, path) = ctx.reference_path(y).expect("y reference");
    let err = path.error().expect("invalid path");
    assert_eq!(
        err.summary(),
        "invalid number: 1.5: has fractional part (and 1 more errors)"
    );
    assert_eq!(err.diagnostics.len(), 2);
    assert_eq!(
        err.diagnostics[0].msg,
        "invalid number: 1.5: has fractional part"
    );
    assert_eq!(
        err.diagnostics[1].msg,
        "invalid number: 0.5: has fractional part"
    );
    Ok(())
}

#[test]
fn imported_references_keep_metadata_from_their_own_load() -> Result<(), Error> {
    let mut fs = cuecue::MemFs::new();
    fs.insert(
        "root.cue",
        "package app\nimport \"example.org/app/lib\"\nx: lib.answer",
    );
    fs.insert("lib/lib.cue", "package lib\nanswer: 42");
    let mut ctx = Context::new();
    let mut versions = Vec::new();
    // Change only one piece of metadata between consecutive loads.
    for (n, notes, deps) in [
        (1, false, false),
        (2, false, false),
        (2, true, false),
        (2, true, true),
    ] {
        let module = "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"";
        let extra = if deps { "\ndeps: {}" } else { "" };
        fs.insert("cue.mod/module.cue", format!("{module}{extra}"));
        let excluded = format!("@if(extra)\npackage lib\nextra: {n}");
        fs.insert("lib/extra.cue", &excluded);
        if notes {
            fs.insert("lib/notes.txt", "notes");
        }
        let app = ctx.load(&fs, "", &[".".into()])?[0];
        let field = ctx.lookup(app, "x").expect("import reference");
        let (root, _) = ctx.reference_path(field).expect("library root");
        versions.push((root, excluded, notes, deps));
    }
    for (root, excluded, notes, deps) in versions {
        let lib = ctx.build_instance(root).expect("imported package");
        let ignored = lib
            .ignored_files
            .iter()
            .find(|(path, _, _)| path == "lib/extra.cue")
            .and_then(|(_, _, file)| file.as_ref())
            .expect("excluded source");
        assert_eq!(ignored.src, excluded);
        assert_eq!(
            lib.other_files.iter().any(|name| name == "notes.txt"),
            notes
        );
        assert_eq!(lib.module.as_ref().expect("module").declares_deps, deps);
    }
    Ok(())
}

#[test]
fn shared_expression_operands_keep_the_alias_path() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "refs.cue",
        r"base: {
            x: 1
            y: x
            z: x + 2
            bound: >2
            both: >0 & <3
            split: >0
            split: <5
            choice: *1 | 2
            missing: x.missing
        }
        alias: base",
    )?;
    for field in ["x", "y", "z", "bound", "both", "split", "choice", "missing"] {
        let path = format!("alias.{field}");
        let v = ctx.lookup(root, &path).expect("alias member");
        let target = ctx.dereference(v).expect("target");
        let expected = if field == "y" { "base.x" } else { &path };
        assert_eq!(ctx.path_string(target), expected);
        let (_, operands) = ctx.expr(v);
        let count = if matches!(field, "x" | "bound") { 1 } else { 2 };
        assert_eq!(operands.len(), count, "{field}");
        for arg in &operands {
            assert_eq!(ctx.path_string(*arg), path, "{field}");
        }
        if field == "y" {
            assert_eq!(ctx.incomplete_kind(operands[0]), Kind::TOP);
            let (base, scope) = ctx.reference_path(operands[0]).expect("scope");
            assert_eq!(base, root);
            assert_eq!(scope.selectors(), [Selector::Field("base")]);
        }
    }
    for (field, expected, count) in [
        ("bound", "alias.bound", 1),
        ("both", "alias.both", 2),
        ("split", "alias.split", 2),
        ("choice", "base.choice", 2),
    ] {
        let v = ctx.lookup(root, &format!("alias.{field}")).expect("alias");
        let data = ctx.eval(v);
        for (_, operands) in [ctx.eval_expr(v), ctx.expr(data)] {
            assert_eq!(operands.len(), count, "{field}");
            for arg in operands {
                assert_eq!(ctx.path_string(arg), expected, "{field}");
            }
        }
    }
    Ok(())
}

#[test]
fn expression_paths_distinguish_list_arguments_and_slice_bounds() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "refs.cue",
        r"base: {a: and([1, int]), o: or([1, 2]), l: [1, 2], f: or(l), s: l[:1],
            e: {or([1, 2])}, ref: {or(l)}}
        alias: base",
    )?;
    for parent in ["base", "alias"] {
        for (field, list) in [("a", "a"), ("o", "o"), ("f", "l"), ("e", "e"), ("ref", "l")] {
            let v = ctx
                .lookup(root, &format!("{parent}.{field}"))
                .expect("call");
            let (_, operands) = ctx.expr(v);
            assert_eq!(operands.len(), 2);
            for (i, operand) in operands.into_iter().enumerate() {
                assert_eq!(ctx.path_string(operand), format!("{parent}.{list}[{i}]"));
            }
        }
        let path = format!("{parent}.s");
        let v = ctx.lookup(root, &path).expect("slice");
        let (_, operands) = ctx.expr(v);
        assert_eq!(ctx.path_string(operands[0]), path);
        assert!(!ctx.exists(operands[1]));
        assert_eq!(ctx.path_string(operands[1]), "");
        assert_eq!(ctx.path_string(operands[2]), path);
    }
    Ok(())
}

#[test]
fn semantic_list_operands_select_defaults_and_remake_empty_results() -> Result<(), Error> {
    use cuecue::{Kind, Op};

    let mut ctx = Context::new();
    for (name, expected) in [("and", Op::And), ("or", Op::Or)] {
        let root = ctx.compile_str("expr.cue", &format!("a: {name}(*[1, 2] | [3])"))?;
        let a = ctx.lookup(root, "a").expect("call");
        let (op, args) = ctx.expr(a);
        assert_eq!(op, expected);
        assert_eq!(args.len(), 2);
        for (i, operand) in args.into_iter().enumerate() {
            assert_eq!(ctx.path_string(operand), format!("a[{i}]"));
            assert_eq!(ctx.int64(operand)?, [1, 2][i]);
        }
        for list in ["[]", "{x: 1}"] {
            let root = ctx.compile_str("expr.cue", &format!("a: {name}({list})"))?;
            let a = ctx.lookup(root, "a").expect("call");
            let (op, args) = ctx.expr(a);
            assert_eq!(op, Op::None);
            assert_eq!(args.len(), 1);
            let result = args[0];
            assert_eq!(ctx.path_string(result), "a");
            if name == "and" {
                assert_eq!(ctx.incomplete_kind(result), Kind::TOP);
                assert!(ctx.value_err(result).is_none());
            } else {
                let err = ctx.value_err(result).expect("empty disjunction");
                let diagnostic = &ctx.task_error(&err).diagnostics[0];
                assert_eq!(diagnostic.msg, "empty list in call to or");
                assert!(diagnostic.incomplete);
            }
        }
    }
    Ok(())
}
