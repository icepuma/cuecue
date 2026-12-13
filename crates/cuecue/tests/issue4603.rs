//! CUE v0.18.0 does not finish within 10 seconds on these inputs. Check the results and
//! bound the evaluator's work without depending on machine speed.
use cuecue::{Context, Error, Limits};

fn check(archive: &str, expression: Option<&str>, expected: &str) -> Result<(), Error> {
    let (_, source) = archive
        .split_once("-- in/in.cue --\n")
        .expect("benchmark must contain in.cue");
    let mut ctx = Context::new();
    ctx.set_limits(Limits {
        max_steps: 512,
        max_depth: 64,
        max_vertices: 256,
    });
    let root = ctx.compile_str("in.cue", source)?;
    let value = match expression {
        Some(expr) => ctx.compile_expr(root, expr)?,
        None => root,
    };
    assert_eq!(ctx.export_json(value)?, expected);
    // The original inputs need at most 13 unifications and 8 disjuncts.
    let stats = ctx.stats();
    assert!(
        stats.unifications <= 32 && stats.disjuncts <= 16,
        "{stats:?}"
    );
    Ok(())
}

#[test]
fn count_fields_after_inline_unification() -> Result<(), Error> {
    check(
        include_str!("../../../tests/bench/cases/issues/4603.txtar"),
        None,
        r#"{"n":true}"#,
    )
}

#[test]
fn missing_field_in_default_struct() -> Result<(), Error> {
    check(
        include_str!("../../../tests/bench/cases/issues/4603-helm.txtar"),
        None,
        r#"{"Helm":{"values":{}},"t":false}"#,
    )
}

#[test]
fn optional_field_in_list_comprehension() -> Result<(), Error> {
    let archive = include_str!("../../../tests/bench/cases/issues/4603-list.txtar");
    // Run the benchmark's -e r selection and the standalone file independently.
    check(archive, Some("r"), "false")?;
    check(archive, None, r#"{"a":{},"r":false}"#)
}
