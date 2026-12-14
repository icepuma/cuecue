//! Compare every loaded instance before CLI data placement or schema selection.
//! The regular corpus checks those transforms separately against Go.
use crate::{Expect, corpus_dir, load_corpus};
use cuecue::{Context, Error, Value};

#[derive(Debug, PartialEq, Eq)]
struct Output {
    json: Result<String, Error>,
    validation: Result<(), Error>,
    selections: Result<Vec<Result<String, Error>>, Error>,
}

// Keep the full diagnostics, including paths, position order and incomplete flags.
fn output(ctx: &mut Context, root: Value, expressions: &[String]) -> Output {
    let selections = if expressions.is_empty() {
        Ok(Vec::new())
    } else {
        ctx.expressions(root, expressions).map(|values| {
            values
                .into_iter()
                .map(|(_, v)| ctx.export_json(v))
                .collect()
        })
    };
    Output {
        json: ctx.export_json(root),
        validation: ctx.validate(root, true),
        selections,
    }
}

#[test]
fn incremental_matches_cold_corpus() -> Result<(), String> {
    let cases = load_corpus(&corpus_dir())?;
    let (mut inputs, mut load_errors, mut reused) = (0, 0, 0);
    for case in &cases {
        let fs = case.files.iter().cloned().collect();
        let (loader, positional, opts) = super::arguments(case, &fs)?;
        let instances = match loader.load_args(&positional) {
            Ok(instances) => instances,
            Err(err) => {
                let Expect::Error(want) = &case.expect else {
                    return Err(format!("{}: {err}", case.id));
                };
                assert_eq!(err.to_string().trim(), want.trim(), "{}", case.id);
                load_errors += 1;
                continue;
            }
        };
        for (index, instance) in instances.iter().enumerate() {
            inputs += 1;
            // Drop the cold arena before retaining two generations in the other context.
            let expected = {
                let mut cold = super::context();
                cold.build(instance)
                    .map(|v| output(&mut cold, v, &opts.exprs))
            };
            let mut ctx = super::context();
            let mut previous = None;
            for generation in 0..2 {
                let built = ctx.build_incremental(instance, previous.as_ref());
                let actual = built
                    .as_ref()
                    .map(|b| output(&mut ctx, b.value(), &opts.exprs));
                assert_eq!(
                    actual.as_ref().map_err(|e| *e),
                    expected.as_ref(),
                    "{} instance {index} generation {generation}",
                    case.id
                );
                previous = built.ok();
                if let Some(build) = &previous {
                    if generation == 0 {
                        assert!(build.reused_fields().is_empty(), "{}", case.id);
                    }
                    reused += build.reused_fields().len();
                }
            }
        }
    }
    assert!(inputs > 0 && reused > 0);
    println!(
        "Verified {} cases, {inputs} instances, {load_errors} load errors, {reused} reused fields",
        cases.len()
    );
    Ok(())
}
