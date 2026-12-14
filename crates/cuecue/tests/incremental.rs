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
    for fields in [
        "result: ({x:input+1}).x * 2",
        "result: len([for i in [input] if i>0 {i}])",
        "result: [input+1][0] * 2",
        "let tmp = ({a: input*2} & {a: int})\nresult: tmp.a + 1\nsecond: tmp.a + 2",
        r#"xs: {for v in [input, input+1] { "n\(v)": v*10 }}
           result: len([for v in xs if v>15 {v}])"#,
    ] {
        let mut ctx = Context::new();
        let mut previous = None;
        for (input, scratch) in [(1, 0), (1, 1), (-1, 1)] {
            let instance = package(&format!("input: {input}\nscratch: {scratch}\n{fields}"))?;
            let next = ctx.build_incremental(&instance, previous.as_ref())?;
            if (input, scratch) == (1, 1) {
                assert!(
                    next.reused_fields().iter().any(|f| f == "result"),
                    "{fields}"
                );
            }
            let mut cold = ctx.fresh();
            let expected = cold.build(&instance)?;
            assert_eq!(
                ctx.export_json(next.value()),
                cold.export_json(expected),
                "{fields}: {:?}",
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

#[test]
fn dynamic_fields_keep_independent_scalars_and_refresh_readers()
-> Result<(), Box<dyn std::error::Error>> {
    for label in ["(key)", r#""\(key)""#] {
        let mut ctx = Context::new();
        let mut previous = None;
        let mut previous_key = None;
        for (key, input, edit, result) in [
            ("target", 2, 0, 5),
            ("target", 2, 1000, 5),
            ("target", 7, 1000, 15),
            ("other", 7, 1000, 4),
            ("other", 7, 1, 4),
            ("target", 7, 1, 15),
        ] {
            let instance = package(&format!(
                "key: \"{key}\"\ninput: {input}\nedit: {edit}\nstable: 6*7\ntarget: *3 | int\n{label}: input*2\nresult: target+1"
            ))?;
            let next = ctx.build_incremental(&instance, previous.as_ref())?;
            let mut cold = ctx.fresh();
            let fresh = cold.build(&instance)?;
            assert_eq!(
                ctx.export_json(next.value())?,
                cold.export_json(fresh)?,
                "{label}"
            );
            let value = ctx.lookup(next.value(), "result").expect("computed result");
            assert_eq!(ctx.int64(value)?, result, "{label}");
            if previous_key == Some(key) {
                assert!(
                    next.reused_fields().iter().any(|name| name == "stable"),
                    "{label} input={input} edit={edit}: {:?}",
                    next.reused_fields()
                );
            }
            previous_key = Some(key);
            previous = Some(next);
        }
    }
    Ok(())
}

#[test]
fn quoted_labels_do_not_alias_definitions_or_hidden_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let source = |edit, public| {
        package(&format!(
            "edit: {edit}\n\"fixed key\": 6*7\n\"#name\": {public}\n#name: 100\nresult: #name+1\n\"_private\": {public}\n_private: 5\nvisible: _private+1"
        ))
    };
    let mut ctx = Context::new();
    let mut previous = ctx.build_incremental(&source(0, 1)?, None)?;
    for (edit, public) in [(100, 1), (100, 9)] {
        let instance = source(edit, public)?;
        let next = ctx.build_incremental(&instance, Some(&previous))?;
        let mut cold = ctx.fresh();
        let fresh = cold.build(&instance)?;
        assert_eq!(ctx.export_json(next.value())?, cold.export_json(fresh)?);
        for selector in [r#""fixed key""#, "result", "visible"] {
            assert!(
                next.reused_fields().iter().any(|name| name == selector),
                "{selector}"
            );
        }
        for selector in [r##""#name""##, r#""_private""#] {
            assert_eq!(
                next.reused_fields().iter().any(|name| name == selector),
                public == 1,
                "{selector}"
            );
        }
        previous = next;
    }
    Ok(())
}

#[test]
fn dynamic_key_collision_reports_current_conjuncts_and_recovers()
-> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    let mut snapshots = Vec::new();
    for (key, input, edit, conflict) in [
        ("other", 3, 0, false),
        ("other", 3, 10, false),
        ("steady", 3, 10, true),
        ("steady", 21, 10, false),
        ("steady", 21, 1000, false),
        ("steady", 7, 1000, true),
        ("other", 7, 1000, false),
    ] {
        let instance = package(&format!(
            "key: \"{key}\", input: {input}, edit: {edit}, steady: 6*7, (key): input*2, result: steady+1"
        ))?;
        let next = ctx.build_incremental(&instance, previous.as_ref())?;
        let mut cold = ctx.fresh();
        let fresh = cold.build(&instance)?;
        let expected = cold.export_json(fresh);
        assert_eq!(expected.is_err(), conflict);
        assert_eq!(ctx.export_json(next.value()), expected);
        if conflict {
            assert!(!next.reused_fields().iter().any(|s| s == "steady"));
        }
        snapshots.push((next.value(), expected));
        previous = Some(next);
    }
    for (value, expected) in snapshots {
        assert_eq!(ctx.export_json(value), expected);
    }
    Ok(())
}

fn producer_package(
    keys: (&str, &str),
    a: i64,
    b: i64,
    pad: i64,
) -> Result<Instance, cuecue::LoadError> {
    let (first, second) = keys;
    let mut fs = MemFs::new();
    fs.insert(
        "a.cue",
        format!(
            r#"package test
left: *0 | int
a: {a}, "pad a": {pad}, keyA: "{first}"
(keyA): a*2, "fixed a": 40+1
rightRead: right+2"#
        ),
    );
    fs.insert(
        "b.cue",
        format!(
            r#"package test
b: {b}, keyB: "{second}", "pad b": {pad}
"\(keyB)": b*3, "fixed b": 41+1
right: *0 | int
leftRead: left+1"#
        ),
    );
    fs.insert(
        "result.cue",
        format!(
            r#"package test
"extra key": *0 | int
total: leftRead*100 + rightRead
"edit": {pad}, fixed: 20+22, result: total*2"#
        ),
    );
    Ok(Loader::new(&fs, "").load(&[".".into()])?.remove(0))
}

#[test]
fn swapping_dynamic_producers_preserves_independent_fields_across_files()
-> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    let mut history = Vec::new();
    let mut inputs = [2, 7];
    // Exchange both producers, including a quoted field that has no identifier.
    // After each move, edit only quoted literals, then an input to one producer.
    let moves = [
        ("left", "right"),
        ("right", "left"),
        ("extra key", "left"),
        ("left", "extra key"),
        ("right", "extra key"),
        ("extra key", "right"),
    ];
    for (round, keys) in moves.into_iter().cycle().take(12).enumerate() {
        for step in 0..3 {
            if step == 2 {
                inputs[round % 2] += 5;
            }
            let pad = if step == 0 { 0 } else { 10000 };
            let instance = producer_package(keys, inputs[0], inputs[1], pad)?;
            let build = ctx.build_incremental(&instance, previous.as_ref())?;
            let mut cold = ctx.fresh();
            let fresh = cold.build(&instance)?;
            let expected = cold.export_json(fresh)?;
            assert_eq!(
                ctx.export_json(build.value())?,
                expected,
                "{keys:?} step {step}"
            );
            let position = cold.position(fresh, "fixed").expect("fixed label");
            assert_eq!(
                ctx.position(build.value(), "fixed").as_ref(),
                Some(&position)
            );
            if previous.is_some() {
                for field in ["fixed", r#""fixed a""#, r#""fixed b""#] {
                    assert!(
                        build.reused_fields().iter().any(|name| name == field),
                        "{keys:?} step {step} {field}: {:?}",
                        build.reused_fields()
                    );
                }
            }
            // The edit between moves must actually reuse the transitive
            // reader so the next edit exercises its saved dependencies.
            if step == 1 {
                assert!(
                    build.reused_fields().iter().any(|name| name == "result"),
                    "{keys:?}: {:?}",
                    build.reused_fields()
                );
            }
            history.push((build.value(), expected, position));
            previous = Some(build);
        }
    }
    for (value, expected, position) in history.into_iter().rev() {
        assert_eq!(ctx.export_json(value)?, expected);
        assert_eq!(ctx.position(value, "fixed"), Some(position));
    }
    Ok(())
}

#[test]
fn dynamic_producers_collide_and_separate_in_different_files()
-> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    let mut history = Vec::new();
    for first in ["left", "right", "extra key"] {
        for second in ["right", "left", "extra key"] {
            // Different expressions can contribute the same value, then conflict
            // after only the first input changes. The next edit removes the error.
            for a in [3, 1000, 3] {
                let instance = producer_package((first, second), a, 2, 0)?;
                let build = ctx.build_incremental(&instance, previous.as_ref())?;
                let mut cold = ctx.fresh();
                let fresh = cold.build(&instance)?;
                let expected = cold.export_json(fresh);
                assert_eq!(expected.is_err(), first == second && a != 3);
                assert_eq!(
                    ctx.export_json(build.value()),
                    expected,
                    "{first} {second} {a}"
                );
                history.push((build.value(), expected));
                previous = Some(build);
            }
        }
    }
    for (value, expected) in history {
        assert_eq!(ctx.export_json(value), expected);
    }
    Ok(())
}

#[test]
fn let_chain_tracks_expression_and_input_edits() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    let mut history = Vec::new();
    for (base, offset, pad, reuse_result) in [
        (2, 1, 0, false),
        (2, 1, 1000, true),
        (2, 5, 1000, false),
        (2, 5, 1, true),
        (7, 5, 1, false),
    ] {
        let instance = package(&format!(
            "base: {base}\npad: {pad}\nlet A = base + {offset}\nlet B = A * 2\nresult: B + 1\nfixed: 20 + 22"
        ))?;
        let build = ctx.build_incremental(&instance, previous.as_ref())?;
        let mut cold = ctx.fresh();
        let fresh = cold.build(&instance)?;
        let expected = cold.export_json(fresh)?;
        assert_eq!(ctx.export_json(build.value())?, expected);
        let reused = |field: &str| build.reused_fields().iter().any(|name| name == field);
        assert_eq!(reused("result"), reuse_result, "{base} {offset} {pad}");
        assert_eq!(reused("fixed"), previous.is_some());
        history.push((build.value(), expected));
        previous = Some(build);
    }
    for (value, expected) in history {
        assert_eq!(ctx.export_json(value)?, expected);
    }
    Ok(())
}

#[test]
fn replacing_a_self_binding_invalidates_selector_reads() -> Result<(), Box<dyn std::error::Error>> {
    let source = |expr| package(&format!("a: 2\nlet S = {expr}\nresult: S.a + 1"));
    let mut ctx = Context::new();
    let first = ctx.build_incremental(&source("self")?, None)?;
    let edited = source("{a: 9}")?;
    let second = ctx.build_incremental(&edited, Some(&first))?;
    assert_eq!(ctx.export_json(second.value())?, r#"{"a":2,"result":10}"#);
    assert_eq!(ctx.export_json(first.value())?, r#"{"a":2,"result":3}"#);
    Ok(())
}
