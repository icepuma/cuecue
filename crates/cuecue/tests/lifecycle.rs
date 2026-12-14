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
