use cuecue::Context;

#[test]
fn for_source_publishes_pending_arc_types() {
    for (fields, incomplete) in [
        ("if true {T: c.t}", true),
        ("for v in [c.t] {T: v}", true),
        ("if true {T: c.t & _}", true),
        ("if true {T: {c.t}}", true),
        ("if true {T: c.t & {}}", false),
        (r#"if true {T: {k:"v"}}"#, false),
        (r#"if true {("T"): c.t}"#, false),
        ("T: c.t", false),
        ("T: _, if true {T:c.t}", false),
    ] {
        let src = format!(
            r#"out: #R.data
c: t: k: "v"
#R: {{
    values: {{{fields}}}
    data: [for k, v in values {{v.k}}]
}}"#
        );
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", &src).expect("compile");
        let result = ctx.export_json(root);
        if incomplete {
            let err = result.expect_err(fields);
            assert_eq!(err.diagnostics[0].path, "#R.data.0", "{fields}");
            assert_eq!(
                err.diagnostics[0].msg, "v.k undefined as v is incomplete (type _)",
                "{fields}"
            );
        } else {
            assert_eq!(
                result.expect(fields),
                r#"{"out":["v"],"c":{"t":{"k":"v"}}}"#
            );
        }
    }
}
