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
