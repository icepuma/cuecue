use cuecue::{Context, Error, Limits};

#[test]
fn cancel_from_another_thread_and_replace_context() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str("input.cue", "answer: 6*7")?;
    let token = ctx.cancel_token();
    let observer = ctx.cancel_token();
    assert!(!observer.is_cancelled());
    std::thread::spawn(move || token.cancel())
        .join()
        .expect("cancellation thread");
    assert!(observer.is_cancelled());
    let error = ctx
        .export_json(value)
        .expect_err("host limit must stop evaluation");
    assert!(
        error.to_string().contains("evaluation cancelled"),
        "{error}"
    );

    let previous = ctx.id();
    ctx = ctx.fresh();
    assert_ne!(ctx.id(), previous);
    assert!(!ctx.cancel_token().is_cancelled());
    let value = ctx.compile_str("input.cue", "answer: 6*7")?;
    assert_eq!(ctx.export_json(value)?, r#"{"answer":42}"#);
    Ok(())
}

#[test]
fn fresh_context_preserves_host_limits() -> Result<(), Error> {
    let mut ctx = Context::new();
    ctx.set_limits(Limits {
        max_steps: 0,
        ..Limits::default()
    });
    let mut next = ctx.fresh();
    let value = next.compile_str("input.cue", "answer: 6*7")?;
    let error = next
        .export_json(value)
        .expect_err("host limit must stop evaluation");
    assert!(
        error
            .to_string()
            .contains("evaluation step budget exhausted"),
        "{error}"
    );
    Ok(())
}

#[test]
fn cancellation_inside_a_host_call_stops_its_result() -> Result<(), Error> {
    use cuecue::{
        Kind,
        builtin::{Mode, Package, Val},
    };
    let mut registry = cuecue::registry();
    registry.register(Package::new("host").dyn_func(
        "Stop",
        &[],
        Kind::INT,
        Mode::Concrete,
        std::sync::Arc::new(|call| {
            Context::in_call(call, |ctx, _| ctx.cancel_token().cancel());
            Ok(Val::int(42))
        }),
    ));
    let mut ctx = Context::with_registry(registry).fresh();
    let value = ctx.compile_str("input.cue", "import \"host\"\nanswer: host.Stop()")?;
    let error = ctx
        .export_json(value)
        .expect_err("host requested cancellation");
    assert!(
        error.to_string().contains("evaluation cancelled"),
        "{error}"
    );
    Ok(())
}

#[test]
fn cancellation_applies_to_completed_values_and_survives_fallbacks() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str("input.cue", "answer: *42 | 7")?;
    assert_eq!(ctx.export_json(value)?, r#"{"answer":42}"#);
    ctx.cancel_token().cancel();
    for error in [
        ctx.export_json(value).expect_err("cancelled export"),
        ctx.validate(value, true).expect_err("cancelled validation"),
    ] {
        assert!(
            error.to_string().contains("evaluation cancelled"),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn limits_apply_after_import_and_before_returning_cached_results() -> Result<(), Error> {
    let limits = cuecue::SizeLimits {
        max_string_bytes: 3,
        max_list_len: 1,
        max_struct_fields: 1,
        ..cuecue::SizeLimits::default()
    };
    for (source, reason) in [
        (r#""four""#, "string byte limit exceeded"),
        (r#"#Hidden: "four""#, "string byte limit exceeded"),
        (r#"x: *"four" | "ok""#, "string byte limit exceeded"),
        ("x: *[1,2] | [3]", "list length limit exceeded"),
        ("[1,2]", "list length limit exceeded"),
        ("a: 1, b: 2", "struct field limit exceeded"),
    ] {
        let mut src = Context::new();
        let value = src.compile_str("input.cue", source)?;
        src.export_json(value)?;
        let mut dst = src.fresh();
        dst.set_size_limits(limits);
        let copy = dst.import_value(&src, value);
        let err = dst
            .validate(copy, true)
            .expect_err("import must respect limits");
        assert!(err.to_string().contains(reason), "{source}: {err}");
        src.set_size_limits(limits);
        let err = src
            .export_json(value)
            .expect_err("cached value must respect limits");
        assert!(err.to_string().contains(reason), "{source}: {err}");
    }
    Ok(())
}

#[test]
fn arena_limit_includes_reserved_slots_and_resets_with_the_context() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str("input.cue", "x: 1")?;
    ctx.export_json(value)?;
    let bytes = ctx.arena_bytes();
    assert!(bytes > 0);
    ctx.set_size_limits(cuecue::SizeLimits {
        max_arena_bytes: bytes,
        ..Default::default()
    });
    assert_eq!(ctx.export_json(value)?, r#"{"x":1}"#);
    ctx.set_size_limits(cuecue::SizeLimits {
        max_arena_bytes: bytes - 1,
        ..Default::default()
    });
    let error = ctx
        .export_json(value)
        .expect_err("reserved slots exceed the budget");
    assert_eq!(
        ctx.stop_reason(),
        Some("evaluation arena byte limit exceeded")
    );
    assert!(
        error
            .to_string()
            .contains("evaluation arena byte limit exceeded")
    );
    ctx = ctx.fresh();
    assert_eq!(ctx.arena_bytes(), 0);
    assert_eq!(ctx.stop_reason(), None);
    Ok(())
}
