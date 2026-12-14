//! Compare every loaded instance before CLI data placement or schema selection.
//! The regular corpus checks those transforms separately against Go.
use crate::{Expect, corpus_dir, load_corpus};
use cuecue::{Context, Error, File, Instance, Value, syntax::Decl};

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

// Replace a real input without moving any tag or embed injection offsets.
// For data-only instances and packages without an editable field, add a file.
fn edit(instance: &Instance, number: &str, seed: usize) -> Instance {
    let mut edited = instance.clone();
    let mut targets = Vec::new();
    for (index, file) in edited.files.iter().enumerate() {
        if !file.injections.is_empty() {
            continue;
        }
        let ast = &file.parsed.ast;
        for decl in &ast[ast.file.decls] {
            let value = match decl {
                Decl::Field(field) => field.value,
                Decl::Let { expr, .. } => *expr,
                _ => continue,
            };
            targets.push((index, ast[value].span));
        }
    }
    if !targets.is_empty() {
        let (index, span) = targets[seed % targets.len()];
        let file = &mut edited.files[index];
        let valid = file.parsed.is_ok();
        let mut src = file.src.clone();
        src.replace_range(span.start as usize..span.end as usize, number);
        *file = File::parse(file.path.clone(), src, file.language_version.clone());
        assert!(
            !valid || file.parsed.is_ok(),
            "{}: {:?}",
            file.path,
            file.parsed.diagnostics
        );
        return edited;
    }
    edited.files.push(File::parse(
        "incremental_edit.cue".into(),
        format!("editInput: {number}\neditResult: editInput + 1\n"),
        instance.language_version.clone(),
    ));
    edited
}

#[test]
fn incremental_matches_cold_corpus() -> Result<(), String> {
    let cases = load_corpus(&corpus_dir())?;
    let (mut inputs, mut load_errors, mut reused) = (0, 0, 0);
    let mut edited_reuse = 0;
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
            let mut ctx = super::context();
            let mut previous = None;
            let mut history = Vec::new();
            // Change one expression twice, then vary the target across files
            // and declarations. Use the same sequence on every platform.
            let seed = inputs * 7919;
            for (generation, change) in [
                None,
                None,
                Some(("31415", 0)),
                Some(("2", 0)),
                Some(("73", seed)),
                None,
            ]
            .into_iter()
            .enumerate()
            {
                let edited = change.map(|(n, target)| edit(instance, n, target));
                let input = edited.as_ref().unwrap_or(instance);
                let expected = {
                    let mut cold = super::context();
                    cold.build(input).map(|v| output(&mut cold, v, &opts.exprs))
                };
                let built = ctx.build_incremental(input, previous.as_ref());
                let actual = built
                    .as_ref()
                    .map(|b| output(&mut ctx, b.value(), &opts.exprs));
                assert_eq!(
                    actual.as_ref().map_err(|e| *e),
                    expected.as_ref(),
                    "{} instance {index} generation {generation}",
                    case.id
                );
                if let Ok(build) = built {
                    if generation == 0 {
                        assert!(build.reused_fields().is_empty(), "{}", case.id);
                    }
                    if generation == 1 {
                        reused += build.reused_fields().len();
                    } else if change.is_some() {
                        edited_reuse += build.reused_fields().len();
                    }
                    history.push((generation, build.value(), expected));
                    previous = Some(build);
                }
            }
            for (generation, value, expected) in history {
                assert_eq!(
                    Ok(output(&mut ctx, value, &opts.exprs)),
                    expected,
                    "{} instance {index} retained generation {generation}",
                    case.id
                );
            }
        }
    }
    assert!(inputs > 0 && reused > 0 && edited_reuse > 0);
    println!(
        "Verified {} cases, {inputs} instances, {load_errors} load errors, {reused} reused fields, {edited_reuse} reused after edits",
        cases.len()
    );
    Ok(())
}
