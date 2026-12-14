//! Constrained leaves keep their checks and positions across edits.
use cuecue::{Context, Instance, Loader, MemFs};

fn package(source: &str) -> Result<Instance, cuecue::LoadError> {
    let mut fs = MemFs::new();
    fs.insert("input.cue", format!("package test\n{source}"));
    Ok(Loader::new(&fs, "").load(&[".".into()])?.remove(0))
}

#[test]
fn reusing_a_scalar_task_avoids_evaluating_its_operands() -> Result<(), Box<dyn std::error::Error>>
{
    let source = |pad| package(&format!("pad: {pad}, n: int & >=0 & len([1,2,3,4])"));
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&source(0)?, None)?;
    let edited = source(10000)?;
    let before = ctx.stats().unifications;
    let second = ctx.build_incremental(&edited, Some(&first))?;
    let work = ctx.stats().unifications - before;
    let mut cold = ctx.fresh();
    let fresh = cold.build_incremental(&edited, None)?;
    assert_eq!(second.reused_fields(), ["n"]);
    assert!(
        work < cold.stats().unifications,
        "{work} vs {:?}",
        cold.stats()
    );
    assert_eq!(
        ctx.export_json(second.value())?,
        cold.export_json(fresh.value())?
    );
    Ok(())
}

#[test]
fn numeric_bounds_and_validator_reads_survive_a_generation_of_reuse()
-> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    for (pad, base, limit, required) in
        [(0, 2, 5, 3), (1000, 2, 5, 3), (1000, 3, 5, 5), (1, 3, 8, 2)]
    {
        let input = package(&format!(
            "import \"strings\"\npad: {pad}\nbase: {base}\nlimit: {limit}\nrequired: {required}\nn: int & >=0 & <=limit & (base*2)\ns: strings.MinRunes(required)\ns: \"ab\" + \"cd\""
        ))?;
        let build = ctx.build_incremental(&input, previous.as_ref())?;
        let mut cold = ctx.fresh();
        let fresh = cold.build(&input)?;
        assert_eq!(ctx.export_json(build.value()), cold.export_json(fresh));
        for field in ["n", "s"] {
            let hit = build.reused_fields().iter().any(|label| label == field);
            assert_eq!(
                hit,
                previous.is_some() && base == 2,
                "{field} for pad {pad}"
            );
        }
        previous = Some(build);
    }
    Ok(())
}

#[test]
fn an_open_bound_uses_the_current_source_after_an_edit() -> Result<(), Box<dyn std::error::Error>> {
    let source = |pad, base| package(&format!("pad: {pad}, base: {base}, n: int & >=(base+1)"));
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&source(0, 3)?, None)?;
    let edited = source(10000, 3)?;
    let second = ctx.build_incremental(&edited, Some(&first))?;
    assert!(second.reused_fields().iter().any(|f| f == "n"));
    let mut cold = ctx.fresh();
    let fresh = cold.build(&edited)?;
    let fill = |ctx: &mut Context, root| -> Result<_, cuecue::Error> {
        let data = ctx.compile_str("extra.cue", "n: 3")?;
        let result = ctx.unify(&[root, data]);
        ctx.export_json(result)
    };
    let error = fill(&mut ctx, second.value()).expect_err("bound must survive");
    assert_eq!(error, fill(&mut cold, fresh).expect_err("fresh bound"));
    assert_ne!(
        error,
        fill(&mut ctx, first.value()).expect_err("old position")
    );
    let third = ctx.build_incremental(&source(10000, 1)?, Some(&second))?;
    assert!(!third.reused_fields().iter().any(|f| f == "n"));
    assert_eq!(
        fill(&mut ctx, third.value())?,
        r#"{"pad":10000,"base":1,"n":3}"#
    );
    Ok(())
}

#[test]
fn tighter_size_limits_check_intermediate_values() -> Result<(), Box<dyn std::error::Error>> {
    let source = |pad| package(&format!("pad: {pad}, n: int & len([1, 2, 3])"));
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&source(0)?, None)?;
    ctx.set_size_limits(cuecue::SizeLimits {
        max_list_len: 1,
        ..Default::default()
    });
    let second = ctx.build_incremental(&source(1)?, Some(&first))?;
    assert!(!second.reused_fields().iter().any(|f| f == "n"));
    let err = ctx.export_json(second.value()).expect_err("list limit");
    assert!(
        err.to_string().contains("list length limit exceeded"),
        "{err}"
    );
    Ok(())
}

#[test]
fn repeated_equal_scalars_keep_their_origin_and_run_late_checks()
-> Result<(), Box<dyn std::error::Error>> {
    use cuecue::{
        Kind,
        builtin::{Mode, Package, Val},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let mut registry = cuecue::registry();
    registry.register(Package::new("host").dyn_func(
        "Above",
        &[Kind::INT, Kind::INT],
        Kind::BOOL,
        Mode::Validator,
        Arc::new(move |call| {
            observed.fetch_add(1, Ordering::Relaxed);
            Ok(Val::bool(call.int(0)? > call.int(1)?))
        }),
    ));
    let source = |pad| {
        package(&format!(
            "import \"host\"\npad: {pad}, n: 0x11, n: 17, n: host.Above(10)"
        ))
    };
    let mut ctx = Context::with_registry(registry);
    let first = ctx.build_incremental(&source(0)?, None)?;
    let checked = calls.load(Ordering::Relaxed);
    assert!(checked > 0);
    let edited = source(10000)?;
    let second = ctx.build_incremental(&edited, Some(&first))?;
    assert!(second.reused_fields().iter().any(|f| f == "n"));
    assert_eq!(calls.load(Ordering::Relaxed), 2 * checked);
    let mut cold = ctx.fresh();
    let fresh = cold.build(&edited)?;
    let n = ctx.lookup(second.value(), "n").expect("reused n");
    let other = cold.lookup(fresh, "n").expect("fresh n");
    assert_eq!(ctx.literal_text(n), cold.literal_text(other));
    let conflict = |ctx: &mut Context, root| -> Result<_, cuecue::Error> {
        let data = ctx.compile_str("extra.cue", "n: 18")?;
        let result = ctx.unify(&[root, data]);
        ctx.export_json(result)
    };
    assert_eq!(
        conflict(&mut ctx, second.value()),
        conflict(&mut cold, fresh)
    );
    Ok(())
}

#[test]
fn a_constrained_cycle_tracks_the_concrete_input_across_edits()
-> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    for (pad, base) in [(0, 3), (1000, 3), (0, -2), (1, 4)] {
        let input = package(&format!(
            "pad: {pad}, base: {base}, a: b, b: a, a: >=0, b: base*2"
        ))?;
        let build = ctx.build_incremental(&input, previous.as_ref())?;
        let mut cold = ctx.fresh();
        let fresh = cold.build(&input)?;
        assert_eq!(ctx.export_json(build.value()), cold.export_json(fresh));
        previous = Some(build);
    }
    Ok(())
}

#[test]
fn selected_literal_reaches_a_changed_yaml_consumer() -> Result<(), Box<dyn std::error::Error>> {
    let source = |pad| {
        package(&format!(
            "import \"encoding/yaml\"\na: +(0x11 | *0x12)\npad: \"{pad}\"\nout: yaml.Marshal(a) + pad"
        ))
    };
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&source("before")?, None)?;
    let edited = source("after")?;
    let second = ctx.build_incremental(&edited, Some(&first))?;
    let mut cold = ctx.fresh();
    let fresh = cold.build(&edited)?;
    let expected = cold.export_json(fresh)?;
    assert!(expected.contains(r"0x12\nafter"), "{expected}");
    assert_eq!(ctx.export_json(second.value())?, expected);
    Ok(())
}

#[test]
fn frozen_edit_releases_obsolete_bound_sources() -> Result<(), Box<dyn std::error::Error>> {
    let source = |pad| {
        package(&format!(
            "pad: {pad}, base: 2, direct: >=(base+1), ref: >=base, selected: +(0x11 | *0x12)"
        ))
    };
    let mut ctx = Context::new();
    let old = source(0)?;
    let parsed = std::sync::Arc::downgrade(&old.files[0].parsed);
    let first = ctx.build_incremental(&old, None)?;
    let edited = source(10000)?;
    let second = ctx.build_incremental(&edited, Some(&first))?;
    for expected in ["direct", "ref", "selected"] {
        assert!(
            second.reused_fields().iter().any(|field| field == expected),
            "{expected}: {:?}",
            second.reused_fields()
        );
    }
    let frozen = ctx.freeze(second.value());
    drop(old);
    drop(ctx);
    assert!(parsed.upgrade().is_none());

    let mut worker = Context::new();
    let schema = frozen.thaw(&mut worker);
    let data = worker.compile_str("extra.cue", "direct: 3, ref: 2")?;
    let result = worker.unify(&[schema, data]);
    assert_eq!(
        worker.export_json(result)?,
        r#"{"pad":10000,"base":2,"direct":3,"ref":2,"selected":18}"#
    );
    Ok(())
}

#[test]
fn referenced_bounds_follow_edits_after_reuse() -> Result<(), Box<dyn std::error::Error>> {
    let source = |pad, base| {
        package(&format!(
            "pad: {pad}, base: {base}, let limit = base + 1, n: <base & >0, m: <limit"
        ))
    };
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&source(0, 5)?, None)?;
    let second = ctx.build_incremental(&source(10000, 5)?, Some(&first))?;
    let edited = source(10000, 2)?;
    let third = ctx.build_incremental(&edited, Some(&second))?;
    for name in ["n", "m"] {
        assert!(second.reused_fields().iter().any(|field| field == name));
        assert!(!third.reused_fields().iter().any(|field| field == name));
    }
    let fill = |ctx: &mut Context, root| -> Result<_, cuecue::Error> {
        let data = ctx.compile_str("extra.cue", "n: 2, m: 3")?;
        let result = ctx.unify(&[root, data]);
        ctx.export_json(result)
    };
    let mut cold = ctx.fresh();
    let expected = cold.build(&edited)?;
    assert_eq!(
        fill(&mut ctx, third.value()).expect_err("new limits"),
        fill(&mut cold, expected).expect_err("fresh limits")
    );
    assert_eq!(
        fill(&mut ctx, second.value())?,
        r#"{"pad":10000,"base":5,"n":2,"m":3}"#
    );
    Ok(())
}
