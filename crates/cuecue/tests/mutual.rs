//! Go CUE’s `cue/testdata/eval/v0.7.txtar` case `mutual.t2`.
use cuecue::{Context, Error};

#[test]
fn mutual_selectors_receive_late_conjuncts() -> Result<(), Error> {
    for (source, expected) in [
        (
            "x: a: a: f: 1\nx: y.a\ny: a: a: e: 1\ny: x.a",
            r#"{"x":{"a":{"a":{"f":1},"e":1},"f":1},"y":{"a":{"a":{"e":1},"f":1},"e":1}}"#,
        ),
        (
            "y: a: a: e: 1\ny: x.a\nx: a: a: f: 1\nx: y.a",
            r#"{"y":{"a":{"a":{"e":1},"f":1},"e":1},"x":{"a":{"a":{"f":1},"e":1},"f":1}}"#,
        ),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", source)?;
        assert_eq!(ctx.export_json(root)?, expected, "{source}");
    }
    Ok(())
}

#[test]
fn mutual_selector_waits_for_the_disjunction() -> Result<(), Error> {
    let source = "x: a: a: f: 1\nx: y.a\ny: a: a: e: 1\ny: x.a";
    // Reading x.a adds f to y.a. That addition comes after each
    // alternative has read y.a, so it cannot add f to the selected x.
    for choice in ["*{e:1} | {f:1}", "{e:1} | {e:1}", "{e:1} | string"] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", &format!("{source}\nx: {choice}"))?;
        assert_eq!(
            ctx.export_json(root)?,
            r#"{"x":{"a":{"a":{"f":1},"e":1},"e":1},"y":{"a":{"a":{"e":1},"f":1},"e":1}}"#,
            "{choice}"
        );
    }
    Ok(())
}

#[test]
fn ambiguous_mutual_selector_reports_both_paths() -> Result<(), Error> {
    let terms = "{a:{a:{f:1},e:1},e:1} | {a:{a:{f:1},e:1},f:1}";
    for (source, alternatives, selector) in [
        (
            "x: a: a: f: 1\nx: y.a\ny: a: a: e: 1\ny: x.a\nx: {e:1} | {f:1}",
            terms,
            4,
        ),
        (
            "y: a: a: e: 1\ny: x.a\nx: a: a: f: 1\nx: y.a\nx: {e:1} | {f:1}",
            terms,
            2,
        ),
        (
            "x: {e:1} | {f:1}\nx: y.a\ny: a: a: e: 1\ny: x.a",
            "{e:1,a:{e:1}} | {f:1,a:{e:1}}",
            4,
        ),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", source)?;
        let mut err = ctx.export_json(root).expect_err("ambiguous selector");
        err.sanitize(std::path::Path::new("."));
        assert_eq!(err.diagnostics.len(), 2, "{source}: {err}");
        let (x, y) = (&err.diagnostics[0], &err.diagnostics[1]);
        assert_eq!(x.path, "x");
        assert_eq!(x.msg, format!("incomplete value {alternatives}"));
        assert_eq!(y.path, "y");
        assert_eq!(
            y.msg,
            format!("unresolved disjunction {alternatives} (type struct)")
        );
        assert_eq!(y.positions, [format!("./in.cue:{selector}:4")]);
    }
    Ok(())
}

#[test]
fn nested_selector_reads_the_active_outer_alternative() -> Result<(), Error> {
    // y first reads x.a while x is trying f:1. Even when f:2 is
    // preferred, that first read has already supplied y.f.
    for (choice, reader, expected) in [
        (
            "*{a:{f:1}} | {a:{f:2}}",
            "x.a",
            r#"{"x":{"a":{"f":1},"e":1},"y":{"a":{"e":1},"f":1}}"#,
        ),
        (
            "{a:{f:1}} | *{a:{f:2}}",
            "x.a",
            r#"{"x":{"a":{"f":2},"e":1},"y":{"a":{"e":1},"f":1}}"#,
        ),
        (
            "*{a:{f:1}} | {a:{f:2}}",
            "k: x.a",
            r#"{"x":{"a":{"f":1},"e":1},"y":{"a":{"e":1},"k":{"f":1}}}"#,
        ),
    ] {
        let source = format!("x: {choice}\nx: y.a\ny: *{{a:{{e:1}}}} | {{a:{{e:2}}}}\ny: {reader}");
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", &source)?;
        assert_eq!(ctx.export_json(root)?, expected, "{source}");
    }
    Ok(())
}

#[test]
fn missing_field_in_a_disjunct_fails_at_its_reader() -> Result<(), Error> {
    for choice in [
        "{a:1}|{a:2}",
        "*{a:1}|{a:2}",
        "{a:{}}|{b:{}}",
        "{a:{}}|{a:{f:1}}",
        "{a:1}|int",
    ] {
        for (read, message) in [
            ("y.k", "undefined field: k"),
            ("y[0]", "index out of range [0] with length 0"),
        ] {
            let source = format!("x: {choice}\nx: {{b:{read}}}\ny: x.b");
            let mut ctx = Context::new();
            let root = ctx.compile_str("in.cue", &source)?;
            let mut err = ctx.export_json(root).expect_err("missing field");
            err.sanitize(std::path::Path::new("."));
            let ds = &err.diagnostics;
            let mixed = choice == "{a:1}|int";
            assert_eq!(ds.len(), if mixed { 3 } else { 1 }, "{source}: {err}");
            if mixed {
                assert_eq!(ds[0].path, "x");
                assert_eq!(ds[0].msg, "2 errors in empty disjunction:");
                assert_eq!(ds[1].path, "x");
                assert_eq!(
                    ds[1].msg,
                    format!(
                        "conflicting values {{b:{read}}} and int (mismatched types struct and int)"
                    )
                );
                assert_eq!(ds[1].positions, ["./in.cue:1:10", "./in.cue:2:4"]);
            }
            let missing = ds.last().expect("reader diagnostic");
            assert_eq!(missing.path, "x.b");
            assert_eq!(missing.msg, message);
            assert_eq!(missing.positions, ["./in.cue:2:9", "./in.cue:2:5"]);
        }
    }
    Ok(())
}
