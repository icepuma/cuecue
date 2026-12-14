//! Go CUE v0.18.0 Value.Fields and iterator selectors.
use cuecue::{Context, Error, FieldEntry, FieldOption, Selector, Value};

fn selectors(ctx: &mut Context, v: Value, opts: &[FieldOption]) -> Result<String, Error> {
    let entries = ctx.fields_with(v, opts).map_err(|e| ctx.task_error(&e))?;
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            FieldEntry::Pattern(p) => {
                out.push(Selector::format_path(&[p.selector()]).expect("pattern"));
            }
            FieldEntry::Field(f) => {
                let suffix = if f.optional {
                    "?"
                } else if f.required {
                    "!"
                } else {
                    ""
                };
                out.push(format!("{}{suffix}", f.selector));
            }
        }
    }
    Ok(out.join(" "))
}

#[test]
fn field_options_apply_in_order() -> Result<(), Error> {
    use FieldOption::{All, Concrete, Definitions, Final, Hidden, Optional, Patterns};
    let mut ctx = Context::new();
    let v = ctx.compile_str(
        "in.cue",
        r#"a:1,b?:int,c!:bool,#D:int,_h:2,_#E:string,[=~"^x"]:string"#,
    )?;
    for (opts, expected) in [
        (&[][..], "a c"),
        (&[All], "a b? c! #D _h _#E"),
        (&[Patterns(true)], r#"[=~"^x"] a c"#),
        (&[Final], "a c"),
        (&[Concrete], "a c"),
        (&[Optional(true)], "a b? c!"),
        (&[Hidden(true)], "a c #D _h _#E"),
        (&[Definitions(true)], "a c #D"),
        (&[Final, All], "a b? c #D _h _#E"),
        (&[All, Concrete], "a b? c"),
        (&[Hidden(true), Definitions(false)], "a c _h"),
        (&[All, Final], "a c"),
    ] {
        assert_eq!(selectors(&mut ctx, v, opts)?, expected, "{opts:?}");
    }
    let fields = ctx.value_fields(v).map_err(|e| ctx.task_error(&e))?;
    let missing = fields[1].1;
    let err = ctx.value_err(missing).expect("missing required field");
    let d = &ctx.task_error(&err).diagnostics[0];
    assert_eq!(d.path, "c");
    assert_eq!(d.msg, "field is required but not present");
    assert!(d.incomplete);
    assert_eq!(selectors(&mut ctx, v, &[Optional(true)])?, "a b? c!");
    Ok(())
}

#[test]
fn child_errors_and_defaults_preserve_field_iteration() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (src, expected) in [
        ("a:1&2,b:3", "a b"),
        ("*{a:1}|{b:2}", "a"),
        ("x:x+1", "x"),
        ("a:int", "a"),
    ] {
        let v = ctx.compile_str("in.cue", src)?;
        assert_eq!(selectors(&mut ctx, v, &[])?, expected);
    }
    for (src, expected) in [
        ("[1,2,...int]", "[>=2] 0 1"),
        ("3", ""),
        ("_", ""),
        ("_|_", ""),
    ] {
        let v = ctx.compile_str("in.cue", src)?;
        assert!(selectors(&mut ctx, v, &[]).is_err());
        assert_eq!(
            selectors(&mut ctx, v, &[FieldOption::Patterns(true)])?,
            expected
        );
    }
    Ok(())
}

#[test]
fn required_field_keeps_alias_path_and_declaration_error() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "v:{a!:1},w:v")?;
    let alias = ctx.lookup(root, "w").expect("alias");
    let fields = ctx.value_fields(alias).map_err(|e| ctx.task_error(&e))?;
    let missing = fields[0].1;
    assert_eq!(ctx.path_string(missing), "w.a");
    let err = ctx.value_err(missing).expect("missing required field");
    assert_eq!(ctx.task_error(&err).diagnostics[0].path, "v.a");
    let declared = ctx
        .fields_with(alias, &[FieldOption::All])
        .map_err(|e| ctx.task_error(&e))?;
    assert!(
        matches!(&declared[..], [FieldEntry::Field(f)] if f.required && ctx.int64(f.value)? == 1)
    );
    Ok(())
}

#[test]
fn patterns_and_elements_keep_the_original_default_path() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "x: *[1,...int] | false")?;
    let x = ctx.lookup(root, "x").expect("x");
    let entries = ctx
        .fields_with(x, &[FieldOption::Patterns(true)])
        .map_err(|e| ctx.task_error(&e))?;
    assert!(
        matches!(&entries[..], [FieldEntry::Pattern(p),FieldEntry::Field(f)]
        if !p.is_index() && ctx.path_string(p.value) == "x"
            && ctx.path_string(p.filter) == "x" && ctx.path_string(f.value) == "x[0]")
    );
    Ok(())
}

#[test]
fn field_errors_use_the_original_receiver_unless_the_error_has_a_path() -> Result<(), Error> {
    for (input, field_path, list_path) in [
        ("x: a\na: 1", "x", "a"),
        ("x: a\na: b\nb: 1", "x", "b"),
        ("x: a\na: *true | false", "x", "a"),
        ("x: a\na: _|_", "x", "a"),
        ("x: a\na: 1 & 2", "a", "a"),
        ("x: a\na: *{a:1} | *{b:2} | true", "x", "a"),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("alias.cue", input)?;
        let x = ctx.lookup(root, "x").expect("field x");
        let err = ctx.value_fields(x).expect_err("no concrete struct");
        assert_eq!(
            ctx.task_error(&err).diagnostics[0].path,
            field_path,
            "{input}"
        );
        let err = ctx.value_list(x).expect_err("no concrete list");
        assert_eq!(
            ctx.task_error(&err).diagnostics[0].path,
            list_path,
            "{input}"
        );
    }
    Ok(())
}

#[test]
fn fields_keep_the_alias_parent_after_resolving_the_target() -> Result<(), Error> {
    for input in ["{b: _|_}", "{b: 1 & 2}", "*{b: 1} | {c: 2}"] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("alias.cue", &format!("x: a\na: {input}"))?;
        let x = ctx.lookup(root, "x").expect("field x");
        let fields = ctx.value_fields(x).map_err(|e| ctx.task_error(&e))?;
        assert_eq!(fields.len(), 1);
        assert_eq!(ctx.path_string(fields[0].1), "x.b", "{input}");
    }
    Ok(())
}

#[test]
fn inspection_before_and_after_eval() -> Result<(), Error> {
    for (schema, closed, recursive, subsumes, fields) in [
        ("{x:1,y?:int}", false, false, true, "x y?"),
        ("close({x:1,y?:int})", true, false, true, "x y?"),
        ("#T", true, true, true, "x y?"),
        ("{x:1,y!:int}", false, false, true, "x y!"),
        ("{x:1,[string]:int}", false, false, false, "x"),
        ("*{x:1}|{x:2}", false, false, true, "x"),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str(
            "in.cue",
            &format!("#T:{{x:1,y?:int}},a:{schema},b:a,c:{{x:1,y:2}}"),
        )?;
        let original = ctx.lookup_field(root, "b").expect("alias");
        let other = ctx.lookup_field(root, "c").expect("data");
        for v in [original, ctx.eval(original)] {
            assert_eq!(ctx.is_closed(v), closed, "{schema}");
            assert_eq!(ctx.is_closed_recursively(v), recursive, "{schema}");
            assert_eq!(ctx.allows(v, Selector::Field("extra")), !closed, "{schema}");
            assert!(ctx.equals(v, original), "{schema}");
            assert_eq!(ctx.subsumes(v, other), subsumes, "{schema}");
            assert_eq!(
                selectors(&mut ctx, v, &[FieldOption::Optional(true)])?,
                fields,
                "{schema}"
            );
        }
    }
    Ok(())
}

#[test]
fn eval_reports_ambiguous_fields_at_the_resolved_path() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a:{x:1}|{x:2}, b:a")?;
    let original = ctx.lookup_field(root, "b").expect("alias");
    for (v, path) in [(original, "b"), (ctx.eval(original), "a")] {
        let err = selectors(&mut ctx, v, &[FieldOption::Optional(true)]).expect_err("ambiguous");
        assert_eq!(err.diagnostics[0].path, path);
        assert_eq!(err.diagnostics[0].msg, "non-concrete value struct");
    }
    Ok(())
}
