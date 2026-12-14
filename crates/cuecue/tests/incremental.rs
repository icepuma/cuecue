use cuecue::{Context, Instance, Loader, MemFs};

fn package(source: &str) -> Result<Instance, cuecue::LoadError> {
    let mut fs = MemFs::new();
    fs.insert("input.cue", format!("package test\n{source}"));
    Ok(Loader::new(&fs, "").load(&[".".into()])?.remove(0))
}

#[test]
fn edits_match_cold_results_and_preserve_old_values() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    let mut retained = Vec::new();
    // A repeatable edit sequence includes changes of width, division by zero,
    // transitive reads and an edit to a previously reused field.
    let mut seed = 0xa39fu32;
    let mut inputs = [2, 4, 6];
    for _ in 0..64 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let index = (seed >> 16) as usize % 3;
        inputs[index] = (seed >> 24) % 7;
        let [a, b, c] = inputs;
        let instance = package(&format!(
            "a: {a}\nb: {b}\nc: {c}\nsum: a+b\nresult: sum*2\nratio: result/c\nfixed: 123"
        ))?;
        let build = ctx.build_incremental(&instance, previous.as_ref())?;
        let mut cold = ctx.fresh();
        let fresh = cold.build(&instance)?;
        let expected = cold.export_json(fresh);
        assert_eq!(ctx.export_json(build.value()), expected);
        if previous.is_some() {
            assert!(build.reused_fields().iter().any(|s| s == "fixed"));
        }
        retained.push((build.value(), expected));
        previous = Some(build);
    }
    for (old, expected) in retained {
        assert_eq!(ctx.export_json(old), expected);
    }
    Ok(())
}

#[test]
fn a_new_binding_or_context_requires_name_resolution() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&package("a: len([1,2])")?, None)?;
    let edited = package("a: len([1,2])\nlen: 1")?;
    let next = ctx.build_incremental(&edited, Some(&first))?;
    assert_eq!(next.reused_fields(), &[] as &[String]);
    assert!(ctx.export_json(next.value()).is_err());
    let mut other = ctx.fresh();
    let third = other.build_incremental(&package("a: 42")?, Some(&next))?;
    assert_eq!(third.reused_fields(), &[] as &[String]);
    assert_eq!(other.export_json(third.value())?, r#"{"a":42}"#);
    Ok(())
}

#[test]
fn label_alias_can_shadow_a_builtin_in_an_unchanged_field() -> Result<(), Box<dyn std::error::Error>>
{
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&package("n: 2\nv: len([1,2])")?, None)?;
    let changed = package("n~len: 2\nv: len([1,2])")?;
    let mut cold = ctx.fresh();
    let fresh = cold.build(&changed)?;
    let updated = ctx.build_incremental(&changed, Some(&first))?;
    assert_eq!(ctx.export_json(updated.value()), cold.export_json(fresh));
    assert!(!updated.reused_fields().iter().any(|field| field == "v"));
    Ok(())
}

#[test]
fn temporary_reads_survive_a_generation_of_reuse() -> Result<(), Box<dyn std::error::Error>> {
    for expr in [
        "({x:input+1}).x * 2",
        "len([for i in [input] if i>0 {i}])",
        "[input+1][0] * 2",
    ] {
        let mut ctx = Context::new();
        let mut previous = None;
        for (input, scratch) in [(1, 0), (1, 1), (-1, 1)] {
            let instance = package(&format!(
                "input: {input}\nscratch: {scratch}\nresult: {expr}"
            ))?;
            let next = ctx.build_incremental(&instance, previous.as_ref())?;
            let mut cold = ctx.fresh();
            let expected = cold.build(&instance)?;
            assert_eq!(
                ctx.export_json(next.value()),
                cold.export_json(expected),
                "{expr}: {:?}",
                next.reused_fields()
            );
            previous = Some(next);
        }
    }
    Ok(())
}

#[test]
fn nested_struct_reuse_preserves_reads_across_edits() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let input = |base, scratch| {
        package(&format!(
            "base: {base}\nscratch: {scratch}\nstable: {{a: 1, b: a+1}}\nconfig: {{inner: {{value: base*2}}}}\nresult: config.inner.value+1"
        ))
    };
    let first = ctx.build_incremental(&input(3, 0)?, None)?;
    let second = ctx.build_incremental(&input(3, 1)?, Some(&first))?;
    for label in ["stable", "config", "result"] {
        assert!(
            second.reused_fields().iter().any(|name| name == label),
            "{label}"
        );
    }
    let edited = input(7, 1)?;
    let third = ctx.build_incremental(&edited, Some(&second))?;
    assert!(third.reused_fields().iter().any(|name| name == "stable"));
    assert!(
        !third
            .reused_fields()
            .iter()
            .any(|name| matches!(name.as_str(), "config" | "result"))
    );
    let mut cold = ctx.fresh();
    let expected = cold.build(&edited)?;
    assert_eq!(ctx.export_json(third.value())?, cold.export_json(expected)?);
    for build in [first, second] {
        let leaf = ctx
            .lookup(build.value(), "config.inner.value")
            .expect("old leaf");
        assert_eq!(ctx.int64(leaf)?, 6);
    }
    Ok(())
}

#[test]
fn reused_struct_has_current_source_and_conflict_positions()
-> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&package("pad: 0, cfg: {inner: {n: 2+3}}")?, None)?;
    let edited = package("pad: 10000, cfg: {inner: {n: 2+3}}")?;
    let second = ctx.build_incremental(&edited, Some(&first))?;
    assert!(second.reused_fields().iter().any(|name| name == "cfg"));
    let mut cold = ctx.fresh();
    let expected = cold.build(&edited)?;
    let path = "cfg.inner.n";
    let before = ctx.position(first.value(), path).expect("old label");
    let after = ctx.position(second.value(), path).expect("new label");
    assert_ne!(before, after);
    assert_eq!(Some(after), cold.position(expected, path));
    let leaf = ctx.lookup(second.value(), path).expect("new leaf");
    let source = ctx.source(leaf).expect("field declaration");
    assert_eq!(source.text(), "n: 2+3");
    assert!(source.src.contains("pad: 10000"));

    let conflict = |ctx: &mut Context, root| -> Result<_, cuecue::Error> {
        let other = ctx.compile_str("conflict.cue", "cfg: inner: n: 9")?;
        let merged = ctx.unify(&[root, other]);
        Ok(ctx.export_json(merged).expect_err("conflicting leaf"))
    };
    assert_eq!(
        conflict(&mut ctx, second.value())?,
        conflict(&mut cold, expected)?
    );
    Ok(())
}

#[test]
fn lists_and_split_structs_keep_dependencies_after_partial_reuse()
-> Result<(), Box<dyn std::error::Error>> {
    let source = |base, edit| {
        package(&format!(
            "base: {base}\nedit: {edit}\nitems: [base*2, {{n: base+1}}, ...int]\nconfig: {{x: base+2}}\nconfig: {{y: *3 | int}}\ntotal: items[1].n + config.x"
        ))
    };
    let mut ctx = Context::new();
    let mut previous = None;
    for (base, edit) in [(2, 0), (2, 1000), (4, 1000)] {
        let instance = source(base, edit)?;
        let build = ctx.build_incremental(&instance, previous.as_ref())?;
        let mut cold = ctx.fresh();
        let fresh = cold.build(&instance)?;
        assert_eq!(ctx.export_json(build.value())?, cold.export_json(fresh)?);
        if previous.is_some() {
            for field in ["items", "config", "total"] {
                assert_eq!(
                    build.reused_fields().iter().any(|name| name == field),
                    base == 2,
                    "{field}"
                );
            }
        }
        let extend = |ctx: &mut Context, root| -> Result<_, cuecue::Error> {
            let other = ctx.compile_str("extra.cue", r#"items: [_, _, "wrong"]"#)?;
            let merged = ctx.unify(&[root, other]);
            Ok(ctx.export_json(merged).expect_err("rest must be int"))
        };
        assert_eq!(extend(&mut ctx, build.value())?, extend(&mut cold, fresh)?);
        previous = Some(build);
    }
    Ok(())
}
