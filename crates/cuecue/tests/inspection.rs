//! Direct facade checks for source, constraint and syntax inspection.
use cuecue::{Context, Decl, Error, Expr, Kind, LinkTarget, SrcKind};

#[test]
fn documentation_and_attributes_keep_declaration_order() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "docs.cue",
        "x: int\n// First.\nx: { @inner(c), 3 } @field(a) @field(b)\n// Second.\nx: 3\ny: 4",
    )?;
    let x = ctx.lookup(root, "x").expect("x");
    let y = ctx.lookup(root, "y").expect("y");
    assert_eq!(ctx.first_doc(x).as_deref(), Some("First."));
    assert_eq!(ctx.doc_groups(x), ["First.", "Second."]);
    assert_eq!(ctx.first_doc(y), None);
    let attrs = ctx.value_attributes(x);
    assert_eq!(
        attrs
            .iter()
            .map(|a| (a.name.as_str(), a.body.as_str()))
            .collect::<Vec<_>>(),
        [("field", "a"), ("field", "b"), ("inner", "c")]
    );
    assert_eq!(ctx.value_attributes(y), [] as [cuecue::Attr; 0]);
    Ok(())
}

#[test]
fn declared_patterns_intersect_but_an_ellipsis_adds_no_pattern() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("patterns.cue", "x: {[string]:int, [string]:>3}, y: {...}")?;
    let x = ctx.lookup(root, "x").expect("x");
    let y = ctx.lookup(root, "y").expect("y");
    let constraint = ctx.string_pattern(x).expect("all strings");
    for (input, valid) in [("3", false), ("4", true), ("4.5", false)] {
        let data = ctx.compile_str("data.cue", input)?;
        let result = ctx.unify(&[constraint, data]);
        assert_eq!(ctx.validate(result, false).is_ok(), valid, "{input}");
    }
    assert!(ctx.any_field(y).is_some());
    assert!(ctx.string_pattern(y).is_none());
    Ok(())
}

#[test]
fn scalar_syntax_distinguishes_a_builtin_from_its_result() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "func.cue",
        "import \"strings\"\nf: strings.ToUpper\nx: f(\"hi\")",
    )?;
    let f = ctx.lookup(root, "f").expect("function");
    let x = ctx.lookup(root, "x").expect("result");
    assert_eq!(ctx.func_name(f).as_deref(), Some("strings.ToUpper"));
    assert!(matches!(&ctx.scalar_syntax(f), Expr::Builtin(name) if name == "strings.ToUpper"));
    assert_eq!(ctx.func_name(x), None);
    assert!(matches!(&ctx.scalar_syntax(x), Expr::String(s) if s == "HI"));
    Ok(())
}

// Go v0.18.0 cue eval retains y: x + 1 and cue export reports the operand.
#[test]
fn incomplete_operations_retain_their_leaf_expression() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("expr.cue", "x: int\ny: x+1")?;
    let x = ctx.lookup(root, "x").expect("type");
    let y = ctx.lookup(root, "y").expect("operation");
    assert_eq!(ctx.incomplete_error(x), None);
    assert_eq!(
        ctx.incomplete_error(y).as_deref(),
        Some("non-concrete value int in operand to +")
    );
    assert!(
        matches!(&ctx.leaf_syntax_for(y, true), Expr::Binary("+", _, rhs)
        if matches!(rhs.as_ref(), Expr::Num(n) if n.to_string() == "1"))
    );
    let (decls, hoisted, links) = ctx.eval_file_links(root, false, true);
    assert!(hoisted.is_empty() && links.is_empty());
    assert!(
        matches!(&decls[..], [Decl::Field { label, value: Expr::Kind(Kind::INT), .. },
        Decl::Field { label: second, value: Expr::Binary("+", _, _), .. }]
        if label == "x" && second == "y")
    );
    Ok(())
}

#[test]
fn definition_links_target_the_original_field() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("links.cue", "x: int\ny: x")?;
    let (decls, hoisted, links) = ctx.def_file_links(root, false, true);
    assert!(hoisted.is_empty());
    assert!(matches!(&decls[..],
        [Decl::Field { label, link: Some(field), .. },
         Decl::Field { value: Expr::Ref(name, id), .. }]
        if label == "x" && name == label && links == [(*id, LinkTarget::Value(*field))]));
    Ok(())
}

// Go v0.18.0 cue def -e y hoists the shared definition into let K.
#[test]
fn definition_fragments_hoist_shared_references_once() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("refs.cue", "#K: string\ny: [#K, #K]")?;
    let y = ctx.compile_expr(root, "y")?;
    for (decls, hoisted) in [ctx.def_file(y, false), ctx.def_file_for(y, false, false)] {
        assert!(matches!(&decls[..], [Decl::Embed(Expr::List { elems, .. })] if elems.len() == 2));
        assert_eq!(hoisted.len(), 1);
        assert_eq!(hoisted[0].name, "K");
        assert_eq!(hoisted[0].path, "#K");
        assert_eq!(hoisted[0].pkg, None);
    }
    Ok(())
}

#[test]
fn selector_tokens_resolve_to_each_declaration() -> Result<(), Error> {
    let mut ctx = Context::new();
    let source = "input: {port: 42}\nout: input.port";
    let root = ctx.compile_str("tokens.cue", source)?;
    let out = ctx.lookup(root, "out").expect("out");
    let cs = ctx.leaf_conjuncts(out);
    let mut tokens = ctx.reference_tokens(&cs[0].conjunct);
    tokens.sort_by_key(|(src, _)| src.offset);
    assert_eq!(tokens.len(), 2);
    for ((src, value), (name, kind, path)) in tokens.into_iter().zip([
        ("input", SrcKind::Ident, "input"),
        ("port", SrcKind::Selector, "input.port"),
    ]) {
        assert_eq!(src.file, "tokens.cue");
        assert_eq!(src.kind, kind);
        assert_eq!(Some(src.offset as usize), source.rfind(name));
        assert_eq!(ctx.path_string(value), path);
    }
    Ok(())
}

#[test]
fn repeated_filenames_identify_the_struct_in_each_generation() -> Result<(), Error> {
    let mut ctx = Context::new();
    let first = ctx.compile_str("same.cue", "x: {a:1}\nx: {b:2}")?;
    let second = ctx.compile_str("same.cue", "x: {a:3}\nx: {b:4}")?;
    for (root, expected) in [
        (second, [r#"{"a":3}"#, r#"{"b":4}"#]),
        (first, [r#"{"a":1}"#, r#"{"b":2}"#]),
    ] {
        let x = ctx.lookup(root, "x").expect("x");
        assert!(matches!(&ctx.def_syntax_for(x, true), Expr::Struct(fields) if fields.len() == 2));
        let sources = ctx.struct_sources(x);
        assert_eq!(sources.len(), 2);
        for (src, json) in sources.iter().zip(expected) {
            let part = ctx
                .struct_conjunct_vertex(x, src)
                .expect("matching literal");
            assert_eq!(ctx.export_json(part)?, json);
            assert!(ctx.struct_conjunct_vertex(root, src).is_none());
        }
    }
    Ok(())
}

#[test]
fn shared_struct_conjunct_is_independent_of_disjunction_arms() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("choice.cue", "x: {a:1}|{a:2}\nx: {b:3}")?;
    let x = ctx.lookup(root, "x").expect("x");
    assert!(ctx.is_disjunction(x));
    let src = ctx
        .leaf_conjuncts(x)
        .into_iter()
        .filter_map(|c| c.expr)
        .find(|s| s.kind == SrcKind::StructLit)
        .expect("common conjunct");
    let part = ctx
        .struct_conjunct_vertex(x, &src)
        .expect("standalone literal");
    assert_eq!(ctx.export_json(part)?, r#"{"b":3}"#);
    assert!(ctx.is_disjunction(x));
    Ok(())
}
