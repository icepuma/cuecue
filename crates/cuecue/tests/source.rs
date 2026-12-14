//! Original nodes from Go CUE v0.18.0 Value.Source.
use cuecue::{Context, Error, SourceNode};

#[test]
fn references_and_evaluated_values_keep_distinct_sources() -> Result<(), Error> {
    let mut ctx = Context::new();
    let src = r#"a:1, b:a, obj:{x:1}, alias:obj, xs:[a,2], n:int, n:42, s:{x:1}, s:{y:2}, ys:[int],ys:[2], op:1+2, d:*1|2, [=~"^z"]:int, z:3, nest: {obj}, eq:1,eq:1"#;
    let root = ctx.compile_str("in.cue", src)?;
    let file = ctx.source(root).expect("file");
    assert_eq!(file.node, SourceNode::File);
    assert_eq!(file.text(), src);
    for (name, original, evaluated) in [
        ("a", "a:1", "a:1"),
        ("b", "b:a", "a:1"),
        ("obj", "obj:{x:1}", "obj:{x:1}"),
        ("alias", "alias:obj", "obj:{x:1}"),
        ("alias.x", "x:1", "x:1"),
        ("xs[0]", "a", "a:1"),
        ("xs[1]", "2", "2"),
        ("n", "42", "42"),
        ("ys[0]", "2", "2"),
        ("op", "op:1+2", "op:1+2"),
        ("d", "d:*1|2", "d:*1|2"),
        ("z", "3", "3"),
        ("nest.x", "x:1", "x:1"),
        ("eq", "1", "1"),
    ] {
        let v = ctx.lookup(root, name).expect(name);
        let source = ctx.source(v).expect(name);
        assert_eq!(source.text(), original, "{name}");
        if name == "eq" {
            assert!(
                matches!(source.node, SourceNode::Expression(e) if source.ast[e].span.start == 141)
            );
        }
        let eval = ctx.eval(v);
        assert_eq!(
            ctx.source(eval).expect(name).text(),
            evaluated,
            "eval({name})"
        );
    }
    for name in ["s", "ys"] {
        let v = ctx.lookup(root, name).expect(name);
        assert!(ctx.source(v).is_none(), "{name}");
    }
    Ok(())
}

#[test]
fn merged_values_use_the_origin_of_the_selected_scalar() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue",r#"f:int,f:1+2, ref:8,g:int,g:ref, h:int,h:int,i:>0,i:<2,j:int,j:>0,k:int,k:-2,x:string,x:"a\(ref)",v:1,v:2,l:[1+2, -2, ref, int]"#)?;
    for (name, want) in [
        ("f", "1+2"),
        ("g", "8"),
        ("h", "int"),
        ("k", "-2"),
        ("x", r#""a\(ref)""#),
        ("l[0]", "1+2"),
        ("l[1]", "-2"),
        ("l[2]", "ref"),
        ("l[3]", "int"),
    ] {
        let v = ctx.lookup(root, name).expect(name);
        assert_eq!(ctx.source(v).expect(name).text(), want, "{name}");
    }
    for name in ["i", "j", "v"] {
        let v = ctx.lookup(root, name).expect(name);
        assert!(ctx.source(v).is_none(), "{name}");
    }
    Ok(())
}

#[test]
fn source_identity_survives_reused_filenames() -> Result<(), Error> {
    let mut ctx = Context::new();
    let ty = ctx.compile_str("in.cue", "int")?;
    let value = ctx.compile_str("in.cue", "42")?;
    let both = ctx.unify(&[ty, value]);
    let source = ctx.source(both).expect("selected value");
    assert_eq!(source.filename, "in.cue");
    assert_eq!(source.text(), "42");
    assert!(matches!(source.node, SourceNode::Expression(_)));
    assert_eq!(ctx.source(ty).expect("first input").text(), "int");
    let list = ctx.new_list(&[value]);
    let zero = ctx.unify(&[]);
    assert!(ctx.source(list).is_none());
    assert!(ctx.source(zero).is_none());
    Ok(())
}

#[test]
fn syntax_preserves_unary_expressions_and_predeclared_ranges() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "xs:[len, int8, _, (1+2), -0, -(-1), +2, 1 & int, 1|2, (1), [1][0]], a:int8, b:len",
    )?;
    let len = ctx.lookup(root, "xs[0]").expect("builtin");
    assert!(ctx.source(len).is_none());
    for (name, want) in [
        ("xs[1]", "__int & >=-128 & <=127"),
        ("xs[2]", "_"),
        ("xs[3]", "1+2"),
        ("xs[4]", "-0"),
        ("xs[5]", "-(-1)"),
        ("xs[6]", "+2"),
        ("xs[7]", "1 & int"),
        ("xs[8]", "1|2"),
        ("xs[9]", "1"),
        ("xs[10]", "[1][0]"),
        ("a", "a:int8"),
        ("b", "b:len"),
    ] {
        let v = ctx.lookup(root, name).expect(name);
        assert_eq!(ctx.source(v).expect(name).text(), want, "{name}");
    }
    Ok(())
}

#[test]
fn selected_scalar_excludes_enclosing_unification_and_disjunction() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        r#"n:int,n:1 & >=0,u:int,u:1|"x",c:int,c:1+2 & <=3,d:int,d:1&1"#,
    )?;
    for (name, want) in [("n", "1"), ("u", "1"), ("c", "1+2"), ("d", "1")] {
        let v = ctx.lookup(root, name).expect(name);
        assert_eq!(ctx.source(v).expect(name).text(), want, "{name}");
    }
    Ok(())
}

#[test]
fn nested_fields_dynamic_labels_and_comprehensions_retain_syntax() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", r#"a:b:c:1, d: { for r in [{n: "z"}] {(r.n): r.n} }, e: [for i in [1,2] {i*2}], ("q"):7, "name": int, #Def:{x:1}, f:#Def, s:{x:1}&{y:2},t:(1+2)"#)?;
    for (name, want) in [
        ("a", "a:b:c:1"),
        ("a.b", "b:c:1"),
        ("a.b.c", "c:1"),
        ("d.z", "(r.n): r.n"),
        ("e[0]", "{i*2}"),
        ("q", r#"("q"):7"#),
        ("name", r#""name": int"#),
        ("#Def", "#Def:{x:1}"),
        ("f", "f:#Def"),
        ("f.x", "x:1"),
        ("s", "s:{x:1}&{y:2}"),
        ("t", "t:(1+2)"),
    ] {
        let v = ctx.lookup(root, name).expect(name);
        assert_eq!(ctx.source(v).map(|s| s.text()), Some(want), "{name}");
    }
    Ok(())
}

#[test]
fn scoped_expressions_and_imported_fields_use_their_own_files() -> Result<(), Error> {
    let mut ctx = Context::new();
    let mut fs = cuecue::MemFs::new();
    fs.insert(
        "cue.mod/module.cue",
        "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"",
    );
    fs.insert(
        "a.cue",
        "package app\nimport \"example.org/app/lib\"\nx:lib.#D",
    );
    fs.insert("b.cue", "package app\ny:2");
    fs.insert("lib/lib.cue", "package lib\n#D:{answer: 42}");
    let root = ctx.load(&fs, "", &[".".into()])?[0];
    assert!(ctx.source(root).is_none());
    let x = ctx.lookup(root, "x.answer").expect("answer");
    let source = ctx.source(x).expect("import");
    assert_eq!(source.filename, "lib/lib.cue");
    assert_eq!(source.text(), "answer: 42");
    let y = ctx.lookup(root, "y").expect("y");
    assert_eq!(ctx.source(y).expect("y").filename, "b.cue");
    let expr = ctx.compile_expr_as(root, "y + 3", "expr.cue")?;
    let source = ctx.source(expr).expect("expression");
    assert_eq!(source.filename, "expr.cue");
    assert_eq!(source.text(), "y + 3");
    Ok(())
}

#[test]
fn operands_with_a_shared_start_keep_their_own_expression() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "a:{b:{c:1}}, q:a.b.c, r:1+2*3,t:1+2+3,u:[1,2][0],j:(1+2)*3",
    )?;
    for (name, left, right) in [
        ("q", "a.b", None),
        ("r", "1", Some("2*3")),
        ("t", "1+2", Some("3")),
        ("u", "[1,2]", Some("0")),
        ("j", "1+2", Some("3")),
    ] {
        let v = ctx.lookup(root, name).expect(name);
        let (_, args) = ctx.expr(v);
        assert_eq!(ctx.source(args[0]).map(|s| s.text()), Some(left), "{name}");
        assert_eq!(ctx.source(args[1]).map(|s| s.text()), right, "{name}");
    }
    Ok(())
}

#[test]
fn value_positions_prefer_the_source_then_the_last_expression() -> Result<(), Error> {
    use cuecue::flow::TaskError;
    for (input, expected) in [
        ("x: 1", "1:1"),
        ("x: int\nx: 1", "2:4"),
        ("x:1\nx:int", "1:3"),
        ("x:1\nx:1", "1:3"),
        ("x:1\nx:2", "2:3"),
        ("x: 1+2\nx:int", "1:4"),
        ("x:int\nx:y\ny:3", "3:3"),
        ("x:>0\nx:<2", "2:3"),
        ("x:{a:1}\nx:{b:2}", "2:3"),
        ("x:[1]\nx:[int]", "2:3"),
        ("x:string\nx:string", "1:3"),
        ("x:y\ny:42", "1:1"),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("pos.cue", input)?;
        let x = ctx.lookup(root, "x").expect("x");
        let err = TaskError::at(ctx.pos(x), "position");
        let locations = &ctx.task_error(&err).diagnostics[0].positions;
        assert_eq!(locations, &[format!("./pos.cue:{expected}")], "{input}");
    }
    Ok(())
}

#[test]
fn value_filename_distinguishes_a_reference_from_its_target() -> Result<(), Error> {
    let mut ctx = Context::new();
    let mut fs = cuecue::MemFs::new();
    fs.insert("a.cue", "package app\nx: y\nmerged: int");
    fs.insert("b.cue", "package app\ny: 42\nmerged: 1");
    let root = ctx.load(&fs, "", &[".".into()])?[0];
    for (path, file) in [("x", "a.cue"), ("y", "b.cue"), ("merged", "b.cue")] {
        let value = ctx.lookup(root, path).expect(path);
        assert!(
            ctx.value_file(value).is_some_and(|s| s.ends_with(file)),
            "{path}"
        );
    }
    let print = ctx.builtin("tool/cli", "Print").expect("tool builtin");
    let id = ctx.lookup_field(print, "$id").expect("task identifier");
    assert_eq!(ctx.value_file(id).as_deref(), Some("tool/cli"));
    Ok(())
}
