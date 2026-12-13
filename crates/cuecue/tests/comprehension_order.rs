//! Field order from Go CUE v0.18.0, including `cue/testdata/eval/let.txtar` issue 2166.
use cuecue::{Context, Error};

#[test]
fn let_lookup_starts_queued_dynamic_fields() -> Result<(), Error> {
    for (source, expected) in [
        (
            r#"out: {
                _i: {a: "d", b: "e"}
                for k, v in _i {
                    let T = v
                    (T): "1"
                }
            }"#,
            r#"{"out":{"e":"1","d":"1"}}"#,
        ),
        // Only a key that reads the let must wait for the other tasks.
        (
            r#"for v in ["d","e","f"] {let T = v, (v): T}"#,
            r#"{"d":"d","e":"e","f":"f"}"#,
        ),
        (
            r#"for v in ["d","e","f"] {let T = v, (T): T, ("b\(v)"): T}"#,
            r#"{"f":"f","bd":"d","e":"e","be":"e","d":"d","bf":"f"}"#,
        ),
    ] {
        let mut ctx = Context::new();
        let value = ctx.compile_str("in.cue", source)?;
        assert_eq!(ctx.export_json(value)?, expected, "{source}");
    }
    Ok(())
}
