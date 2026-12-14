use cuecue::{Context, Error, FrozenValue, Kind, Literal, Selector};

#[test]
fn workers_can_apply_different_inputs_to_the_same_frozen_schema() -> Result<(), Error> {
    fn assert_shareable<T: Send + Sync>() {}
    assert_shareable::<FrozenValue>();
    let mut source = Context::new();
    let schema = source.compile_str("schema.cue", "n: int & >0\ndouble: n*2\nextra: *42 | int")?;
    let frozen = source.freeze(schema);
    drop(source);
    let workers = [1, 2, 3].map(|n| {
        let schema = frozen.clone();
        std::thread::spawn(move || -> Result<(), Error> {
            assert_eq!(schema.kind(), Kind::STRUCT);
            let mut ctx = Context::new();
            let local = schema.thaw(&mut ctx);
            let data = ctx.compile_str("input.cue", &format!("n: {n}"))?;
            let result = ctx.unify(&[local, data]);
            assert_eq!(
                ctx.export_json(result)?,
                format!(r#"{{"n":{n},"double":{},"extra":42}}"#, n * 2)
            );
            Ok(())
        })
    });
    for worker in workers {
        worker.join().expect("worker completed")?;
    }
    let mut ctx = Context::new();
    let local = frozen.thaw(&mut ctx);
    let bad = ctx.compile_str("invalid.cue", "n: -1")?;
    let result = ctx.unify(&[local, bad]);
    assert!(ctx.export_json(result).is_err());
    Ok(())
}

#[test]
fn read_a_shared_field_and_override_its_default_after_thaw() -> Result<(), Error> {
    let mut src = Context::new();
    let root = src.compile_str(
        "shared.cue",
        "a: {\n// Default name.\nname: *\"first\" | string @unit(label)\n}\nb: a",
    )?;
    let field = src.lookup(root, "b.name").expect("shared field");
    let doc = src.doc(field).expect("field documentation");
    let declaration = src.source(field).expect("original field").text().to_owned();
    let frozen = src.freeze(field);
    drop(src);
    assert_eq!(
        frozen.path(),
        [Selector::Field("b"), Selector::Field("name")]
    );
    assert_eq!(frozen.doc(), Some(doc));
    assert_eq!(frozen.attribute("unit").as_deref(), Some("label"));
    assert!(matches!(frozen.literal(), Some(Literal::String(s)) if s == "first"));
    let mut dst = Context::new();
    let local = frozen.thaw(&mut dst);
    assert_eq!(dst.path_string(local), "b.name");
    assert_eq!(dst.source(local).expect("thawed field").text(), declaration);
    assert_eq!(dst.export_json(local)?, r#""first""#);
    let other = dst.compile_str("override.cue", r#""second""#)?;
    let result = dst.unify(&[local, other]);
    assert_eq!(dst.export_json(result)?, r#""second""#);
    Ok(())
}

#[test]
fn frozen_conflicts_keep_both_source_positions() -> Result<(), Error> {
    let mut src = Context::new();
    let bad = src.compile_str("bad.cue", "x: 1\nx: 2")?;
    let frozen = src.freeze(bad);
    let expected = src.export_json(bad).expect_err("conflicting fields");
    assert_eq!(expected.diagnostics[0].positions.len(), 2);
    drop(src);
    let mut dst = Context::new();
    dst.compile_str("unrelated.cue", "x: 3")?;
    let local = frozen.thaw(&mut dst);
    assert_eq!(dst.export_json(local), Err(expected));
    Ok(())
}

#[test]
fn separate_package_arenas_live_until_the_last_snapshot_is_dropped()
-> Result<(), Box<dyn std::error::Error>> {
    use cuecue::{Loader, MemFs};
    use std::sync::Arc;

    let mut host = Context::new();
    let main = host.compile_str("main.cue", "answer: 42")?;
    let before = host.arena_bytes();
    for n in 0..16 {
        let mut fs = MemFs::new();
        fs.insert("input.cue", format!("x: {n}\ny: x+1"));
        let instance = Loader::new(&fs, "").load(&["input.cue".into()])?.remove(0);
        let source = Arc::downgrade(&instance.files[0].parsed);
        let frozen = host.build_frozen(&instance)?;
        let second = frozen.clone();
        drop(instance);
        drop(frozen);
        assert!(source.upgrade().is_some());
        {
            let mut worker = host.fresh();
            let local = second.thaw(&mut worker);
            assert_eq!(
                worker.export_json(local)?,
                format!(r#"{{"x":{n},"y":{}}}"#, n + 1)
            );
        }
        drop(second);
        assert!(source.upgrade().is_none());
        assert_eq!(host.arena_bytes(), before);
    }
    assert_eq!(host.export_json(main)?, r#"{"answer":42}"#);
    Ok(())
}

#[test]
fn isolated_package_inherits_the_host_budget() -> Result<(), Box<dyn std::error::Error>> {
    let mut fs = cuecue::MemFs::new();
    fs.insert("input.cue", "x: 6*7");
    let instance = cuecue::Loader::new(&fs, "")
        .load(&["input.cue".into()])?
        .remove(0);
    let mut host = Context::new();
    host.set_limits(cuecue::Limits {
        max_steps: 0,
        ..Default::default()
    });
    let error = host.build_frozen(&instance).expect_err("no steps allowed");
    assert!(
        error
            .to_string()
            .contains("evaluation step budget exhausted"),
        "{error}"
    );
    assert_eq!(host.stop_reason(), None);
    Ok(())
}

#[test]
fn shared_documentation_keeps_distinct_groups_in_order() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "docs.cue",
        "a: {\n// First\n// line\nx: int\n// Second\nx: 1\n// First\n// line\nx: int\n}\nb: a",
    )?;
    let field = ctx.lookup(root, "b.x").expect("shared field");
    assert_eq!(ctx.doc_groups(field), ["First\nline", "Second"]);
    assert_eq!(ctx.doc(field).as_deref(), Some("First\nline\nSecond"));
    assert_eq!(ctx.freeze(field).doc_groups(), ["First\nline", "Second"]);
    Ok(())
}

#[test]
fn generated_files_retain_positions_and_comments_across_reloads() -> Result<(), Error> {
    use cuecue::{ArgOptions, Converted, Interpreter, Loader, MemFs, PrintOptions};

    let mut host = Context::new();
    host.set_interpreter(Interpreter::new(|schema| {
        let title = schema.src.trim();
        let head = format!("// {title}\n");
        let offset = schema.src.find('{').expect("schema");
        let map = vec![(
            u32::try_from(head.len()).expect("comment length"),
            u32::try_from(offset).expect("source offset"),
        )];
        Ok(Converted::new(format!("{head}x: 1\n"), map, 1))
    }));
    let mut load = |src: &str| {
        let mut fs = MemFs::new();
        fs.insert("schema.json", src);
        fs.insert("data.json", "{}");
        let args = ["jsonschema:", "schema.json", "json:", "data.json"].map(String::from);
        let mut result =
            host.load_instances(&Loader::new(&fs, ""), &args, &ArgOptions::default())?;
        let mut schema = result.instances.remove(0);
        // Keep only the generated schema to apply to other data.
        schema.data.clear();
        Ok::<_, Error>(schema)
    };
    let old = load("\n{\"title\":\"old\"}")?;
    let new = load("\n\n{\"title\":\"new\"}")?;
    assert_eq!(old.files[0].src, new.files[0].src);
    assert_ne!(old.fingerprint(), new.fingerprint());
    let first = host.build_incremental(&old, None)?;
    let next = host.build_incremental(&new, Some(&first))?;
    assert_eq!(
        host.position(next.value(), "x").as_deref(),
        Some("./schema.json:3:1")
    );
    assert_eq!(
        host.position(first.value(), "x").as_deref(),
        Some("./schema.json:2:1")
    );
    let frozen = host.build_frozen(&old)?;
    drop(host);
    let mut worker = Context::new();
    let local = frozen.thaw(&mut worker);
    assert_eq!(
        worker.position(local, "x").as_deref(),
        Some("./schema.json:2:1")
    );
    let opts = PrintOptions::default();
    let mut out = worker.print_linked(local, &opts);
    let kept = worker
        .build_instance(local)
        .expect("retained schema")
        .clone();
    worker.add_file_head(&mut out, Some(&kept), None);
    assert!(out.format(&opts).contains(r#"// {"title":"old"}"#));
    Ok(())
}

#[test]
fn standalone_schema_comments_belong_to_their_build() -> Result<(), Error> {
    use cuecue::{ArgOptions, Converted, Interpreter, Loader, MemFs, PrintOptions};

    let mut host = Context::new();
    host.set_interpreter(Interpreter::new(|schema| {
        Ok(Converted::new(
            format!("// {}\nx: 1", schema.src),
            vec![],
            1,
        ))
    }));
    let mut load = |title: &str| {
        let mut fs = MemFs::new();
        fs.insert("schema.json", format!(r#"{{"title":"{title}"}}"#));
        let args = ["jsonschema:", "schema.json"].map(String::from);
        host.load_instances(&Loader::new(&fs, ""), &args, &ArgOptions::default())
    };
    let old = load("old")?;
    let new = load("new")?;
    let render = |ctx: &mut Context, value, inst: &cuecue::Instance| {
        let opts = PrintOptions::default();
        let mut out = ctx.print_linked(value, &opts);
        ctx.add_file_head(&mut out, Some(inst), None);
        out.format(&opts)
    };
    let before = render(&mut host, old.values[0].value, &old.instances[0]);
    let after = render(&mut host, new.values[0].value, &new.instances[0]);
    assert!(before.contains(r#"// {"title":"old"}"#), "{before}");
    assert!(after.contains(r#"// {"title":"new"}"#), "{after}");
    let frozen = host.freeze(old.values[0].value);
    drop(host);
    let mut worker = Context::new();
    let local = frozen.thaw(&mut worker);
    assert_eq!(render(&mut worker, local, &old.instances[0]), before);
    Ok(())
}

#[test]
fn thawed_selectors_report_the_original_operand_when_a_guard_opens() -> Result<(), Error> {
    let mut source = Context::new();
    let schema = source.compile_str("guard.cue", "flag: bool, if flag {out: (1+1).x}")?;
    let frozen = source.freeze(schema);
    drop(source);

    let mut target = Context::new();
    let input = target.compile_str("input.cue", "flag: true")?;
    let schema = frozen.thaw(&mut target);
    let result = target.unify(&[schema, input]);
    let error = target.export_json(result).expect_err("invalid selector");
    assert_eq!(
        error.diagnostics[0].msg,
        "invalid operand 1 + 1 (found int, want list or struct)"
    );
    assert_eq!(error.diagnostics[0].positions, ["./guard.cue:1:28"]);
    Ok(())
}
