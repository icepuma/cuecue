//! Host callbacks must see the same source table as the calling evaluator.
use cuecue::{
    Context, Error, Kind,
    builtin::{Mode, Package, Val},
};
use std::sync::Arc;

#[test]
fn frozen_callback_arguments_retain_their_sources() -> Result<(), Error> {
    let mut registry = cuecue::registry();
    registry.register(Package::new("host").dyn_func(
        "Check",
        &[Kind::STRUCT],
        Kind::INT,
        Mode::Concrete,
        Arc::new(|call| {
            let frozen = Context::in_call(call, |ctx, args| {
                assert_eq!(
                    ctx.position(args[0], "port").as_deref(),
                    Some("./input.cue:2:10")
                );
                ctx.freeze(args[0])
            });
            let mut worker = Context::new();
            let value = frozen.thaw(&mut worker);
            assert_eq!(
                worker.position(value, "port").as_deref(),
                Some("./input.cue:2:10")
            );
            let second = worker
                .compile_str("extra.cue", "port: 82")
                .expect("second source");
            let conflict = worker.unify(&[value, second]);
            let error = worker.export_json(conflict).expect_err("conflicting ports");
            let positions = &error.diagnostics[0].positions;
            assert!(
                positions.iter().any(|p| p.starts_with("./input.cue:2:")),
                "{positions:?}"
            );
            assert!(
                positions.iter().any(|p| p.starts_with("./extra.cue:1:")),
                "{positions:?}"
            );
            Ok(Val::int(42))
        }),
    ));
    let mut ctx = Context::with_registry(registry);
    let value = ctx.compile_str(
        "input.cue",
        "import \"host\"\nconfig: {port: 80}\nanswer: host.Check(config)",
    )?;
    assert_eq!(
        ctx.export_json(value)?,
        r#"{"config":{"port":80},"answer":42}"#
    );
    assert_eq!(
        ctx.position(value, "config.port").as_deref(),
        Some("./input.cue:2:10")
    );
    Ok(())
}
