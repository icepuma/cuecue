//! Node kinds and output from Go CUE v0.18 Value.Syntax and format.Node.
use cuecue::{
    Context, Error,
    SyntaxOption::{self, *},
    Value,
};
use cuecue_format::{FormatOptions, Node};

fn render(ctx: &mut Context, v: Value, options: &[SyntaxOption]) -> String {
    let out = ctx.syntax_with(v, options).expect("syntax");
    let (mut tree, root, _) = out.tree().expect("tree");
    cuecue_format::print(&mut tree, root, &FormatOptions::default())
}

#[test]
fn syntax_root_and_preamble() -> Result<(), Error> {
    let mut ctx = Context::new();
    let zero = ctx.unify(&[]);
    assert!(ctx.syntax_with(zero, &[]).is_none());
    let v = ctx.compile_str("p.cue", "// hi\npackage p\n// doc\na: 1")?;
    assert_eq!(render(&mut ctx, v, &[]), "package p\n\na: 1\n");
    assert_eq!(
        render(&mut ctx, v, &[Docs(false)]),
        "// hi\npackage p\n\n// doc\na: 1\n"
    );
    let out = ctx.syntax_with(v, &[Final]).expect("final");
    let (tree, root, _) = out.tree().expect("tree");
    assert!(matches!(tree.node(root), Node::Struct { .. }));
    let v = ctx.compile_str(
        "strings.cue",
        "import \"strings\"\nx: strings.ToUpper(\"a\")",
    )?;
    assert_eq!(
        render(&mut ctx, v, &[]),
        "import \"strings\"\n\nx: strings.ToUpper(\"a\")\n"
    );
    assert_eq!(render(&mut ctx, v, &[Final]), "{x: \"A\"}");
    Ok(())
}

#[test]
fn raw_fragment_retains_references_and_expands_ranges() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("refs.cue", "a:1, b:a+1")?;
    let b = ctx.lookup(v, "b").expect("b");
    assert_eq!(render(&mut ctx, b, &[]), "1 + 1");
    assert_eq!(render(&mut ctx, b, &[Raw]), "a + 1");
    assert_eq!(render(&mut ctx, b, &[Final]), "2");
    let v = ctx.compile_str("range.cue", "int8")?;
    for opts in [&[Raw][..], &[Final, Raw]] {
        assert_eq!(render(&mut ctx, v, opts), "int & >=-128 & <=127");
    }
    let v = ctx.compile_str("definition.cue", "#D:{z:int}, d:#D")?;
    let d = ctx.lookup(v, "d").expect("d");
    assert_eq!(render(&mut ctx, d, &[Raw]), "#D");
    assert_eq!(render(&mut ctx, d, &[Raw, InlineImports(true)]), "{z: int}");
    Ok(())
}

#[test]
fn syntax_options_follow_call_order() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("options.cue", "a: *1|2 @foo(x), #D: int, _b: 3, x?: string")?;
    assert_eq!(render(&mut ctx, v, &[All, Final]), "{a: 1 @foo(x)}");
    assert_eq!(
        render(&mut ctx, v, &[Final, All, Attributes(false)]),
        "{\n\ta:  1\n\t#D: int\n\t_b: 3\n\tx?: string\n}"
    );
    assert_eq!(
        render(&mut ctx, v, &[Concrete(true), All]),
        "{a: 1 @foo(x)}"
    );
    Ok(())
}

#[test]
fn syntax_places_errors_at_the_value_or_its_fields() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("bad.cue", "a:1,a:2")?;
    assert_eq!(
        render(&mut ctx, v, &[Final]),
        "_|_ // a: conflicting values 2 and 1"
    );
    assert_eq!(
        render(&mut ctx, v, &[Final, ErrorsAsValues(true)]),
        "{\n\ta: _|_ // a: conflicting values 2 and 1\n}"
    );
    let v = ctx.compile_str("alias.cue", "#D:{x:int}, a:#D")?;
    assert_eq!(
        render(&mut ctx, v, &[Concrete(true)]),
        "{\n\ta: x: _|_ // a.x: incomplete value int\n}"
    );
    let v = ctx.compile_str("required.cue", "x: int, y!: string")?;
    assert_eq!(
        render(&mut ctx, v, &[Concrete(true)]),
        "{\n\tx:  _|_ // x: incomplete value int\n\ty!: _|_ // y: field is required but not present\n}"
    );
    Ok(())
}

#[test]
fn import_paths_follow_source_references_across_builds_and_transfers() -> Result<(), Error> {
    let mut fs = cuecue::MemFs::new();
    fs.insert("dep/d.cue", "package dep\n#D: {next?: #D}");
    let mut source = Context::new();
    let mut snapshots = Vec::new();
    // The dependency directory and package name stay the same. The first
    // three references also share one compiled package and hidden field scope.
    for (module, spec, name) in [
        ("a", "\"example.org/a/dep\"", "dep"),
        ("a", "\"example.org/a/dep@v0\"", "dep"),
        ("a", "ref \"example.org/a/dep:dep\"", "ref"),
        ("b", "\"example.org/b/dep\"", "dep"),
    ] {
        fs.insert(
            "cue.mod/module.cue",
            format!("module: \"example.org/{module}\"\nlanguage: version: \"v0.18.0\""),
        );
        fs.insert(
            "root.cue",
            format!("package app\nimport {spec}\nx: {name}.#D"),
        );
        let root = source.load(&fs, "", &[".".into()])?[0];
        let expected = format!("package app\n\nimport {spec}\n\nx: {name}.#D\n");
        let path = spec.strip_prefix("ref ").unwrap_or(spec);
        snapshots.push((root, expected, format!("//cue:path: {path}.#D")));
    }
    let mut dest = Context::new();
    for (root, expected, comment) in snapshots {
        let copied = dest.import_value(&source, root);
        for (ctx, v) in [(&mut source, root), (&mut dest, copied)] {
            assert_eq!(render(ctx, v, &[]), expected);
            assert_eq!(render(ctx, v, &[Raw]), expected);
            let inline = render(ctx, v, &[InlineImports(true)]);
            assert!(inline.contains(&comment), "{inline}");
        }
    }
    Ok(())
}
