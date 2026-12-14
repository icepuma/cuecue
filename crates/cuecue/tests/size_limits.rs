//! Opt-in limits on individual values, including intermediate expression results.
use cuecue::{Context, Error, SizeLimits};

fn export(limits: SizeLimits, source: &str) -> Result<String, Error> {
    let mut ctx = Context::new();
    ctx.set_size_limits(limits);
    let value = ctx.compile_str("limits.cue", source)?;
    ctx.export_json(value)
}

fn rejects(limits: SizeLimits, source: &str, message: &str) {
    let err = export(limits, source).expect_err(source);
    assert!(err.to_string().contains(message), "{source}: {err}");
}

#[test]
fn string_and_bytes_limits_count_bytes() -> Result<(), Error> {
    let limits = SizeLimits {
        max_string_bytes: 4,
        ..SizeLimits::default()
    };
    assert_eq!(
        export(limits, r#"a:"éé", b:'x'*4, c:"ab"+"cd""#)?,
        r#"{"a":"éé","b":"eHh4eA==","c":"abcd"}"#
    );
    for src in [
        r#"a:"éé.""#,
        "a:'12345'",
        r#"a:"ab" + "cde""#,
        "a:'ab' + 'cde'",
        r#"a:"ab" * 3"#,
        "a:3 * 'ab'",
        r#"a:"a\(123)b""#,
        r"a:'a\(123)b'",
        r#"a:len("ab" * 3)"#,
        r#"a:("ab" * 3) == _|_"#,
    ] {
        rejects(limits, src, "string byte limit exceeded");
    }
    Ok(())
}

#[test]
fn list_limits_count_elements_after_filtering() -> Result<(), Error> {
    let limits = SizeLimits {
        max_list_len: 2,
        ..SizeLimits::default()
    };
    assert_eq!(
        export(
            limits,
            "a:[1,2],a:[1,...int],b:[for i in [1,2] for j in [1,2] if i==j {i+j}]"
        )?,
        r#"{"a":[1,2],"b":[2,4]}"#
    );
    for src in [
        "a:[1,2,3]",
        "a:[1, for x in [2,3] {x}]",
        "a:[for x in [1,2] for y in [1,2] {x+y}]",
        "a:len([1,2,3])",
    ] {
        rejects(limits, src, "list length limit exceeded");
    }
    Ok(())
}

#[test]
fn struct_limits_count_distinct_declarations_per_struct() -> Result<(), Error> {
    let limits = SizeLimits {
        max_struct_fields: 1,
        ..SizeLimits::default()
    };
    assert_eq!(
        export(limits, "a: {b:1}, a: {b:int}, if false {c:2}")?,
        r#"{"a":{"b":1}}"#
    );
    for src in [
        "a:1, b:2",
        r#"a:1, ("b"):2"#,
        "x:{a:1} & {b:2}",
        "x:{a:1, b?:int}",
        "x:{a:1, #B:2}",
        "x:{a:1, if true {b:2}}",
    ] {
        rejects(limits, src, "struct field limit exceeded");
    }
    Ok(())
}

#[test]
fn fresh_context_keeps_limits_and_clears_the_stop() -> Result<(), Error> {
    let mut ctx = Context::new();
    ctx.set_size_limits(SizeLimits {
        max_string_bytes: 0,
        max_list_len: 0,
        max_struct_fields: 0,
        ..SizeLimits::default()
    });
    let too_large = ctx.compile_str("a.cue", "[1]")?;
    assert!(ctx.export_json(too_large).is_err());
    let mut fresh = ctx.fresh();
    let empty = fresh.compile_str("b.cue", "[]")?;
    assert_eq!(fresh.export_json(empty)?, "[]");
    let field = fresh.compile_str("c.cue", "a: 1")?;
    let err = fresh.export_json(field).expect_err("field limit");
    assert!(
        err.to_string().contains("struct field limit exceeded"),
        "{err}"
    );
    Ok(())
}

#[test]
fn cached_and_frozen_values_obey_vertex_limits() -> Result<(), Error> {
    let mut source = Context::new();
    let value = source.compile_str("input.cue", "a: {b: 1}")?;
    assert_eq!(source.export_json(value)?, r#"{"a":{"b":1}}"#);
    let frozen = source.freeze(value);
    source.set_limits(cuecue::Limits {
        max_vertices: 1,
        ..Default::default()
    });
    let reason = "evaluation vertex budget exhausted";
    let err = source.export_json(value).expect_err("cached value");
    assert!(err.to_string().contains(reason), "{err}");

    let mut worker = source.fresh();
    let imported = frozen.thaw(&mut worker);
    assert_eq!(worker.stop_reason(), Some(reason));
    assert_eq!(worker.kind(imported), cuecue::Kind::BOTTOM);
    let err = worker.export_json(imported).expect_err("frozen value");
    assert!(err.to_string().contains(reason), "{err}");
    Ok(())
}

#[test]
fn nested_import_failure_rejects_the_batch_and_preserves_old_handles() -> Result<(), Error> {
    let mut source = Context::new();
    let small = source.compile_str("small.cue", "a: 1")?;
    let large = source.compile_str("large.cue", &format!("list: [{}]", "1,".repeat(128)))?;
    source.export_json(small)?;
    source.export_json(large)?;
    let instance = source.build_instance(small).expect("first package");
    let parsed = std::sync::Arc::downgrade(&instance.files[0].parsed);

    let mut worker = Context::new();
    let old = worker.compile_str("old.cue", "old: 42")?;
    assert_eq!(worker.kind(old), cuecue::Kind::STRUCT);
    worker.set_limits(cuecue::Limits {
        max_vertices: 32,
        ..Default::default()
    });
    let imported = worker.import_values(&source, &[small, large]);
    assert_eq!(imported.len(), 2);
    for value in imported {
        assert_eq!(worker.kind(value), cuecue::Kind::BOTTOM);
    }
    assert_eq!(worker.kind(old), cuecue::Kind::STRUCT);
    assert!(worker.arena_bytes() < source.arena_bytes());
    let bytes = worker.arena_bytes();
    for _ in 0..128 {
        let value = worker.import_value(&source, small);
        assert_eq!(worker.kind(value), cuecue::Kind::BOTTOM);
    }
    assert_eq!(worker.arena_bytes(), bytes);
    drop(source);
    // Even the first root is discarded when a later root exceeds the budget.
    assert!(parsed.upgrade().is_none());
    assert_eq!(worker.kind(old), cuecue::Kind::STRUCT);
    Ok(())
}

#[test]
fn importing_the_same_zero_value_twice_needs_only_one_vertex() {
    let mut source = Context::new();
    let zero = source.unify(&[]);
    let mut worker = Context::new();
    worker.set_limits(cuecue::Limits {
        max_vertices: 1,
        ..Default::default()
    });
    for _ in 0..2 {
        let imported = worker.import_value(&source, zero);
        assert!(!worker.exists(imported));
        assert_eq!(worker.stop_reason(), None);
    }
    let mut empty = worker.fresh();
    empty.set_limits(cuecue::Limits {
        max_vertices: 0,
        ..Default::default()
    });
    let failed = empty.import_value(&source, zero);
    assert!(empty.exists(failed));
    assert_eq!(
        empty.stop_reason(),
        Some("evaluation vertex budget exhausted")
    );
}

#[test]
fn cancelled_imports_keep_the_first_error_and_existing_packages() -> Result<(), Error> {
    let mut source = Context::new();
    let value = source.compile_str("input.cue", "package data\na: 1")?;
    let frozen = source.freeze(value);
    let mut worker = Context::new();
    let old = worker.import_value(&source, value);
    assert_eq!(
        worker.build_instance(old).expect("old package").package,
        "data"
    );
    worker.cancel_token().cancel();
    let failed = frozen.thaw(&mut worker);
    assert_eq!(worker.kind(failed), cuecue::Kind::BOTTOM);
    assert!(worker.build_instance(failed).is_none());
    assert_eq!(
        worker.build_instance(old).expect("old package").package,
        "data"
    );
    worker.set_size_limits(SizeLimits {
        max_arena_bytes: 0,
        ..Default::default()
    });
    let again = worker.import_value(&source, value);
    assert_eq!(worker.stop_reason(), Some("evaluation cancelled"));
    let err = worker.export_json(again).expect_err("cancelled");
    assert!(err.to_string().contains("evaluation cancelled"), "{err}");
    Ok(())
}

#[test]
fn arena_growth_stops_imports_and_rejects_retries() -> Result<(), Error> {
    let mut source = Context::new();
    let package = source.compile_str(
        "input.cue",
        "package data\nimport \"strings\"\nx: strings.ToUpper(\"a\")",
    )?;
    source.export_json(package)?;
    let mut worker = Context::new();
    // Reserve vertex slots without reserving any environments. The package
    // needs both arenas, so copying it must cross this exact byte limit.
    worker.unify(&[]);
    let bytes = worker.arena_bytes();
    worker.set_size_limits(SizeLimits {
        max_arena_bytes: bytes,
        ..Default::default()
    });
    assert_eq!(worker.stop_reason(), None);
    let imported = worker.import_value(&source, package);
    assert!(worker.arena_bytes() > bytes);
    assert_eq!(worker.kind(imported), cuecue::Kind::BOTTOM);
    assert!(worker.build_instance(imported).is_none());
    let reason = "evaluation arena byte limit exceeded";
    assert_eq!(worker.stop_reason(), Some(reason));
    worker.set_size_limits(SizeLimits::default());
    let again = worker.import_value(&source, package);
    assert_eq!(worker.kind(again), cuecue::Kind::BOTTOM);
    assert_eq!(worker.stop_reason(), Some(reason));
    let mut fresh = worker.fresh();
    let good = fresh.import_value(&source, package);
    assert_eq!(fresh.export_json(good)?, r#"{"x":"A"}"#);
    Ok(())
}

#[test]
fn tighter_limits_recheck_intermediates_in_cached_imports() -> Result<(), Box<dyn std::error::Error>>
{
    let mut fs = cuecue::MemFs::new();
    fs.insert(
        "cue.mod/module.cue",
        "module: \"example.com\"\nlanguage: version: \"v0.18.0\"",
    );
    fs.insert("dep/dep.cue", "package dep\nN: len([1, 2, 3])");
    let mut source = |pad| -> Result<_, cuecue::LoadError> {
        fs.insert(
            "app/main.cue",
            format!("package p\nimport \"example.com/dep\"\nn: dep.N + 1\npad: {pad}"),
        );
        Ok(cuecue::Loader::new(&fs, "")
            .load(&["./app".into()])?
            .remove(0))
    };
    let original = source(0)?;
    let edited = source(1)?;
    let limits = SizeLimits {
        max_list_len: 1,
        ..Default::default()
    };
    let mut cold = Context::new();
    cold.set_size_limits(limits);
    let value = cold.build(&edited)?;
    let expected = cold
        .export_json(value)
        .expect_err("imported list exceeds limit");
    assert!(expected.to_string().contains("list length limit exceeded"));

    let mut ctx = Context::new();
    let first = ctx.build(&original)?;
    assert_eq!(ctx.export_json(first)?, r#"{"n":4,"pad":0}"#);
    ctx.set_size_limits(limits);
    let second = ctx.build(&edited)?;
    assert_eq!(ctx.export_json(second), Err(expected.clone()));

    // An import compiled under a strict limit may first be evaluated
    // under a relaxed limit. Restoring the original limit must recheck it.
    let mut ctx = Context::new();
    ctx.set_size_limits(limits);
    let first = ctx.build(&original)?;
    ctx.set_size_limits(SizeLimits::default());
    assert_eq!(ctx.export_json(first)?, r#"{"n":4,"pad":0}"#);
    ctx.set_size_limits(limits);
    let second = ctx.build(&edited)?;
    assert_eq!(ctx.export_json(second), Err(expected.clone()));

    let mut ctx = Context::new();
    let exact = SizeLimits {
        max_list_len: 3,
        ..Default::default()
    };
    ctx.set_size_limits(exact);
    let first = ctx.build_incremental(&original, None)?;
    ctx.set_size_limits(exact);
    let second = ctx.build_incremental(&edited, Some(&first))?;
    assert!(second.reused_fields().iter().any(|field| field == "n"));
    assert_eq!(ctx.export_json(second.value())?, r#"{"n":4,"pad":1}"#);

    // A prior build owns its import cache independently of the context.
    ctx.set_size_limits(limits);
    ctx.set_size_limits(exact);
    let restored = ctx.build_incremental(&original, Some(&second))?;
    assert_eq!(restored.reused_fields(), &[] as &[String]);
    assert_eq!(ctx.export_json(restored.value())?, r#"{"n":4,"pad":0}"#);

    let mut ctx = Context::new();
    let first = ctx.build_incremental(&original, None)?;
    assert_eq!(ctx.export_json(first.value())?, r#"{"n":4,"pad":0}"#);
    ctx.set_size_limits(limits);
    let second = ctx.build_incremental(&edited, Some(&first))?;
    assert_eq!(ctx.export_json(second.value()), Err(expected));
    Ok(())
}

#[test]
fn cached_and_thawed_reads_use_the_current_limits() -> Result<(), Error> {
    use cuecue::{FieldOption, Kind};
    let limits = SizeLimits {
        max_string_bytes: 3,
        max_list_len: 1,
        max_struct_fields: 1,
        ..SizeLimits::default()
    };
    for (input, reason) in [
        (r#""four""#, "string byte limit exceeded"),
        ("'four'", "string byte limit exceeded"),
        ("[1,2]", "list length limit exceeded"),
        ("a:1,b:2", "struct field limit exceeded"),
    ] {
        let mut source = Context::new();
        let original = source.compile_str("input.cue", input)?;
        let json = source.export_json(original)?;
        let frozen = source.freeze(original);
        let mut worker = source.fresh();
        worker.set_size_limits(limits);
        let copy = frozen.thaw(&mut worker);
        source.set_size_limits(limits);
        for (ctx, value) in [(&mut source, original), (&mut worker, copy)] {
            let err = match frozen.kind() {
                Kind::STRING => ctx.value_string(value).expect_err(input),
                Kind::BYTES => ctx.value_bytes(value).expect_err(input),
                Kind::LIST => ctx.value_list(value).expect_err(input),
                _ => {
                    assert_eq!(frozen.kind(), Kind::STRUCT);
                    ctx.fields_with(value, &[FieldOption::All])
                        .expect_err(input)
                }
            };
            assert!(ctx.task_error(&err).to_string().contains(reason), "{input}");
            assert_eq!(ctx.stop_reason(), Some(reason));
            ctx.set_size_limits(SizeLimits::default());
            assert_eq!(ctx.stop_reason(), Some(reason));
            assert_eq!(ctx.kind(value), frozen.kind());
            assert!(ctx.export_json(value).is_err());
            let mut fresh = ctx.fresh();
            let recovered = frozen.thaw(&mut fresh);
            assert_eq!(fresh.export_json(recovered)?, json);
        }
    }
    Ok(())
}

#[test]
fn cached_literal_checks_selected_default_at_each_read() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str("input.cue", r#"*"four" | "ok""#)?;
    assert!(ctx.literal(value).is_some());
    for bytes in [4, 3] {
        ctx.set_size_limits(SizeLimits {
            max_string_bytes: bytes,
            ..SizeLimits::default()
        });
        assert_eq!(ctx.literal(value).is_some(), bytes == 4);
    }
    assert_eq!(ctx.stop_reason(), Some("string byte limit exceeded"));
    ctx.set_size_limits(SizeLimits::default());
    assert!(ctx.literal(value).is_none());
    Ok(())
}

#[test]
fn length_rechecks_cached_and_thawed_operands() -> Result<(), Error> {
    for (input, message) in [
        ("[1,2]", "list length limit exceeded"),
        (r#""é""#, "string byte limit exceeded"),
        ("'ab'", "string byte limit exceeded"),
    ] {
        let mut source = Context::new();
        let value = source.compile_str("len.cue", input)?;
        source.export_json(value)?;
        let frozen = source.freeze(value);
        let mut worker = source.fresh();
        let copy = frozen.thaw(&mut worker);
        for (ctx, v) in [(&mut source, value), (&mut worker, copy)] {
            ctx.set_size_limits(SizeLimits {
                max_string_bytes: 1,
                max_list_len: 1,
                ..SizeLimits::default()
            });
            let length = ctx.len(v);
            assert_eq!(ctx.stop_reason(), Some(message), "{input}");
            assert_eq!(ctx.kind(length), cuecue::Kind::BOTTOM);
            assert_eq!(ctx.len(v), length);
        }
    }
    Ok(())
}

#[test]
fn lookup_checks_each_cached_parent_without_visiting_siblings() -> Result<(), Error> {
    for (input, path, message) in [
        ("[1,2]", "large[0]", "list length limit exceeded"),
        ("{x:1,y:2,z:3}", "large.x", "struct field limit exceeded"),
    ] {
        let mut ctx = Context::new();
        let value = ctx.compile_str("select.cue", &format!("large: {input}\nok: 3"))?;
        ctx.export_json(value)?;
        ctx.set_size_limits(SizeLimits {
            max_list_len: 1,
            max_struct_fields: 2,
            ..SizeLimits::default()
        });
        let ok = ctx.lookup_field(value, "ok").expect("unrelated field");
        assert_eq!(ctx.int64(ok)?, 3);
        let selected = ctx.lookup_path_value(value, &cuecue::parse_path(path)?.selectors());
        assert_eq!(ctx.stop_reason(), Some(message));
        let err = ctx.value_err(selected).expect("host error");
        assert!(ctx.task_error(&err).to_string().contains(message));
    }
    Ok(())
}

#[test]
fn missing_required_fields_cannot_exceed_the_vertex_budget() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str("required.cue", "x!: int")?;
    ctx.set_limits(cuecue::Limits {
        max_vertices: 32,
        ..Default::default()
    });
    // Each iteration creates an error value for the missing field.
    for _ in 0..=32 {
        let result = ctx.value_fields(value);
        if ctx.stop_reason().is_some() {
            let err = result.expect_err("the last error value exceeded the vertex limit");
            assert!(
                ctx.task_error(&err)
                    .to_string()
                    .contains("evaluation vertex budget exhausted")
            );
            break;
        }
        assert_eq!(result.map_err(|e| ctx.task_error(&e))?.len(), 1);
    }
    assert_eq!(
        ctx.stop_reason(),
        Some("evaluation vertex budget exhausted")
    );
    Ok(())
}

#[test]
fn cached_constraint_literals_use_the_current_byte_limit() -> Result<(), Error> {
    for input in [
        r#"x: >"four""#,
        "import \"strings\"\nx: strings.HasPrefix(\"four\")",
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("bounds.cue", input)?;
        let x = ctx.lookup_field(root, "x").expect("constraint");
        assert_eq!(ctx.constraints(x).len(), 1);
        ctx.set_size_limits(SizeLimits {
            max_string_bytes: 3,
            ..SizeLimits::default()
        });
        assert!(ctx.constraints(x).is_empty());
        assert_eq!(ctx.stop_reason(), Some("string byte limit exceeded"));
        assert_eq!(ctx.validators(x), []);
    }
    Ok(())
}

#[test]
fn validator_arguments_stop_at_the_vertex_limit() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "validator.cue",
        "import \"strings\"\nx: strings.HasPrefix(\"a\")",
    )?;
    let x = ctx.lookup_field(root, "x").expect("validator");
    assert_eq!(ctx.validators(x).len(), 1);
    ctx.set_limits(cuecue::Limits {
        max_vertices: 64,
        ..Default::default()
    });
    for _ in 0..=64 {
        let validators = ctx.validators(x);
        if ctx.stop_reason().is_some() {
            assert_eq!(validators, []);
            break;
        }
        assert_eq!(validators.len(), 1);
    }
    assert_eq!(
        ctx.stop_reason(),
        Some("evaluation vertex budget exhausted")
    );
    Ok(())
}

#[test]
fn cached_length_keeps_the_first_vertex_failure_after_limits_change() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("in.cue", "[1,2]")?;
    ctx.export_json(v)?;
    ctx.set_limits(cuecue::Limits {
        max_vertices: 1,
        ..Default::default()
    });
    let failure = ctx.len(v);
    ctx.set_limits(cuecue::Limits::default());
    assert_eq!(
        ctx.stop_reason(),
        Some("evaluation vertex budget exhausted")
    );
    assert_eq!(ctx.len(v), failure);
    let mut src = ctx.fresh();
    let other = src.compile_str("other.cue", "x: 2")?;
    assert_eq!(ctx.import_value(&src, other), failure);
    Ok(())
}
