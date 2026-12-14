//! Go CUE v0.18 `TestDefaults` and `TestDefaultsOpenLists`.
use cuecue::{Context, Error, Kind, Op, Value};

fn syntax_of(ctx: &mut Context, v: Value) -> String {
    let out = ctx.syntax_with(v, &[]).expect("syntax");
    let (mut tree, expr, _) = out.tree().expect("tree");
    cuecue_format::print(&mut tree, expr, &cuecue_format::FormatOptions::default())
}

#[test]
fn explicit_open_lists_default_to_the_fixed_prefix() -> Result<(), Error> {
    let mut ctx = Context::new();
    for experiment in ["", "@experiment(openlists)\n"] {
        let root = ctx.compile_str("lists.cue", &format!(
            "{experiment}a: [1, 2]\nb: [1, ...int]\n#D: [string, int]\nc: [...]\nd: *[1, ...int] | [2]"
        ))?;
        for path in ["a", "#D"] {
            let v = ctx.lookup(root, path).expect("list");
            assert!(ctx.default(v).is_none(), "{experiment}{path}");
        }
        for (path, expected) in [("b", "[1]"), ("c", "[]"), ("d", "[1]")] {
            let v = ctx.lookup(root, path).expect("open list");
            let d = ctx.default(v).expect("default list");
            assert_eq!(ctx.list_info(d), Some(false));
            assert!(ctx.any_element(d).is_none());
            assert!(ctx.default(d).is_none());
            assert_eq!(ctx.export_json(d)?, expected);
            if path != "d" {
                assert_eq!(ctx.list_info(v), Some(true));
                assert!(ctx.any_element(v).is_some());
            }
        }
    }
    Ok(())
}

#[test]
fn tied_defaults_keep_only_marked_terms_without_changing_the_source() -> Result<(), Error> {
    let mut ctx = Context::new();
    for input in ["*1 | *2 | 3", "(*1 | *2 | 3) & int", "3 | *1 | *2"] {
        let root = ctx.compile_str("defaults.cue", &format!("a: {input}\nb: 1 | 2\nc: 3"))?;
        let a = ctx.lookup(root, "a").expect("a");
        let b = ctx.lookup(root, "b").expect("b");
        let c = ctx.lookup(root, "c").expect("c");
        let d = ctx.default(a).expect("default disjunction");
        assert_eq!(ctx.path_string(d), "a");
        assert!(ctx.default(d).is_none());
        assert_eq!(ctx.incomplete_kind(d), Kind::INT);
        assert!(ctx.equals(d, b));
        assert_eq!(ctx.eval_expr(d).0, Op::Or);
        let rejected = ctx.unify(&[d, c]);
        assert!(ctx.validate(rejected, false).is_err(), "{input}");
        let allowed = ctx.unify(&[a, c]);
        assert_eq!(ctx.int64(allowed)?, 3, "{input}");
    }
    Ok(())
}

#[test]
fn default_keeps_the_parent_of_a_shared_field() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "shared.cue",
        "base: {x: *1 | *2 | string, y: [1,...int]}\nalias: base",
    )?;
    for path in ["alias.x", "alias.y"] {
        let v = ctx.lookup(root, path).expect("shared field");
        let d = ctx.default(v).expect("default");
        assert_eq!(ctx.path_string(d), path);
        if path == "alias.x" {
            assert_eq!(ctx.incomplete_kind(d), Kind::INT);
            assert_eq!(ctx.disjunction(d).expect("tie").values.len(), 2);
        }
    }
    Ok(())
}

#[test]
fn default_keeps_the_selected_source_for_unification() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (input, syntax, excluded) in [
        ("*1 | 2", "1", "2"),
        ("*1 | *2 | 3", "*1 | *2", "3"),
        ("*[1, ...int] | [2]", "[1, ...int]", "[2]"),
        ("*(1 | 2) | 3", "1 | 2", "3"),
    ] {
        let root = ctx.compile_str("arm.cue", &format!("a: {input}\nb: {excluded}"))?;
        let a = ctx.lookup(root, "a").expect("a");
        let b = ctx.lookup(root, "b").expect("b");
        let d = ctx.default(a).expect("default");
        let rejected = ctx.unify(&[d, b]);
        assert!(ctx.validate(rejected, false).is_err(), "{input}");
        assert_eq!(ctx.path_string(rejected), "a", "{input}");
        assert_eq!(syntax_of(&mut ctx, d), syntax, "{input}");
    }
    Ok(())
}

#[test]
fn open_list_default_preserves_its_element_constraint() -> Result<(), Error> {
    let mut ctx = Context::new();
    for input in ["[1, ...int]", "*[1, ...int] | [2]"] {
        let root = ctx.compile_str("list.cue", &format!("a: {input}\nb: [1, 2]\nc: [1, true]"))?;
        let a = ctx.lookup(root, "a").expect("a");
        let b = ctx.lookup(root, "b").expect("b");
        let c = ctx.lookup(root, "c").expect("c");
        let d = ctx.default(a).expect("default");
        let extended = ctx.unify(&[d, b]);
        assert_eq!(ctx.export_json(extended)?, "[1,2]");
        let rejected = ctx.unify(&[d, c]);
        assert!(ctx.validate(rejected, false).is_err(), "{input}");
        assert_eq!(ctx.export_json(d)?, "[1]");
    }
    Ok(())
}

#[test]
fn evaluated_defaults_have_data_syntax() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("eval.cue", "a: [1, ...int]\nb: [1, 2]\nc: *1 | *2 | 3")?;
    let a = ctx.lookup(root, "a").expect("a");
    let b = ctx.lookup(root, "b").expect("b");
    let c = ctx.lookup(root, "c").expect("c");
    let list = ctx.eval(a);
    let prefix = ctx.default(list).expect("default list");
    let extended = ctx.unify(&[prefix, b]);
    assert!(ctx.validate(extended, false).is_err());
    assert_eq!(syntax_of(&mut ctx, prefix), "[1]");
    let alternatives = ctx.eval(c);
    let tie = ctx.default(alternatives).expect("default alternatives");
    assert_eq!(syntax_of(&mut ctx, tie), "1 | 2");
    Ok(())
}

#[test]
fn default_keeps_the_field_declaration() -> Result<(), Error> {
    let mut ctx = Context::new();
    for input in ["*1 | 2", "*1 | *2 | 3", "*[1, ...int] | [2]", "[1, ...int]"] {
        let src = format!("// Doc\na: {input} @tag(foo)");
        let root = ctx.compile_str("field.cue", &src)?;
        let a = ctx.lookup(root, "a").expect("a");
        let d = ctx.default(a).expect("default");
        assert_eq!(ctx.doc(d), ctx.doc(a), "{input}");
        assert_eq!(ctx.attribute(d, "tag").as_deref(), Some("foo"), "{input}");
        assert_eq!(ctx.pos(d), ctx.pos(a), "{input}");
        let decl = ctx.source(a).expect("source").text().to_owned();
        assert_eq!(ctx.source(d).expect("default source").text(), decl);
    }
    Ok(())
}

#[test]
fn flatten_keeps_the_selected_lists_ellipsis() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str(
        "flatten.cue",
        r#"import "list"
a: list.FlattenN([*[1, ...int] | [2]], 0) & [[1, 2]]"#,
    )?;
    assert_eq!(ctx.export_json(value)?, r#"{"a":[[1,2]]}"#);
    Ok(())
}
