use cuecue::{Context, Error, ExportOptions, encoding, exported_data, parse_path};

#[test]
fn lenient_export_keeps_defaults_and_nulls_only_incomplete_values() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str(
        "data.cue",
        r"
        x: int
        y: [1, string, {choice: *3 | 4}]
        z: 1 | 2
        n: 123456789012345678901234567890
        optional?: int
        #Schema: {a: string}
        _hidden: number
    ",
    )?;
    let options = ExportOptions {
        lenient: true,
        paths: &[],
    };
    assert!(ctx.export(v).is_err());
    let data = ctx.export_with_options(v, &options)?;
    assert_eq!(
        data.to_json(),
        r#"{"x":null,"y":[1,null,{"choice":3}],"z":null,"n":123456789012345678901234567890}"#
    );
    assert!(
        ctx.export_with_options(v, &ExportOptions::default())
            .is_err()
    );
    for src in ["x: int, y: 1 & 2", "x: int, #Bad: 1 & 2", "a: [int, 1 & 2]"] {
        let v = ctx.compile_str("bad.cue", src)?;
        let err = ctx.export_with_options(v, &options).expect_err(src);
        assert!(err.to_string().contains("conflicting values"), "{err}");
    }
    ctx.cancel_token().cancel();
    assert!(ctx.export_with_options(v, &options).is_err());
    Ok(())
}

#[test]
fn selected_exports_use_cue_paths_and_report_missing_fields() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("paths.cue", "a: {b: [1, 2]}, x: int, bad: 1 & 2")?;
    let paths = [
        parse_path("a.b[1]")?,
        parse_path("x")?,
        parse_path("a.b[1]")?,
    ];
    let mut options = ExportOptions {
        lenient: true,
        paths: &paths,
    };
    assert_eq!(
        ctx.export_with_options(v, &options)?.to_json(),
        r#"{"a.b[1]":2,"x":null}"#
    );
    options.lenient = false;
    assert!(ctx.export_with_options(v, &options).is_err());
    let missing = [parse_path("a.absent")?];
    options.paths = &missing;
    options.lenient = true;
    assert!(ctx.export_with_options(v, &options).is_err());
    Ok(())
}

#[test]
fn hosts_can_encode_exported_documents() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("data.cue", "a: 42")?;
    let value = ctx.export(v)?;
    let data = exported_data(&value, &[], None);
    let root = data.root().expect("exported document");
    assert_eq!(encoding::encode_yaml(root, false), "a: 42\n");
    assert_eq!(encoding::encode_toml(root).expect("TOML"), "a = 42\n");
    Ok(())
}
