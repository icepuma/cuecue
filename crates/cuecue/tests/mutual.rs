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
