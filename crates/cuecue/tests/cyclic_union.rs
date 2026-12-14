//! An ancestor cycle blocks a union's alternatives. A reference to a closed
//! definition still requires evidence for each field.
use cuecue::{Context, Error};

fn export(constraint: &str, value: &str) -> Result<String, Error> {
    let source = format!(
        "#A: {{path: string}}
#B: {{url: string}}
#N: #A | #B
x: #A | #B
x: {{path: out[0].path{value}}}
out: [x] & [...{constraint}]"
    );
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", &source)?;
    ctx.export_json(root).map_err(|mut err| {
        // Compare in CLI order. The API reports x before out.
        let count = err.diagnostics.len();
        err.sanitize(std::path::Path::new("."));
        assert_eq!(err.diagnostics.len(), count, "duplicate diagnostics");
        err
    })
}

#[test]
fn closed_reference_retains_its_requirement_during_a_cycle() {
    for value in ["", r#" & "ok""#] {
        let err = export("#N", value).expect_err("no branch declared out.0.path");
        let diagnostics = &err.diagnostics;
        assert_eq!(
            diagnostics.len(),
            if value.is_empty() { 2 } else { 1 },
            "{err}"
        );
        assert_eq!(diagnostics[0].path, "out.0.path");
        assert_eq!(diagnostics[0].msg, "field not allowed");
        assert_eq!(diagnostics[0].positions, ["./in.cue:5:5"]);
        if value.is_empty() {
            assert_eq!(diagnostics[1].path, "x.path");
            assert_eq!(diagnostics[1].msg, "incomplete value string");
            assert_eq!(diagnostics[1].positions, ["./in.cue:1:12", "./in.cue:5:11"]);
        }
    }
}

#[test]
fn opened_or_satisfied_requirements_permit_the_field() -> Result<(), Error> {
    for (constraint, kind) in [("(#N)...", "_"), ("(#A | #B)", "_"), ("#A", "string")] {
        let err = export(constraint, "").expect_err("no concrete value");
        assert_eq!(err.diagnostics.len(), 2, "{err}");
        assert_eq!(err.diagnostics[0].path, "out.0.path");
        assert_eq!(err.diagnostics[0].msg, format!("incomplete value {kind}"));
        assert_eq!(err.diagnostics[1].path, "x.path");
        assert_eq!(err.diagnostics[1].msg, "incomplete value string");
        assert_eq!(
            export(constraint, r#" & "ok""#)?,
            r#"{"x":{"path":"ok"},"out":[{"path":"ok"}]}"#,
            "{constraint}",
        );
    }
    Ok(())
}

fn bounded_context() -> Context {
    let mut ctx = Context::new();
    ctx.set_limits(cuecue::Limits {
        max_depth: 64,
        max_steps: 10_000,
        max_vertices: 1_000,
    });
    ctx
}

#[test]
fn list_comprehension_cannot_sum_its_own_result() -> Result<(), Error> {
    let mut ctx = bounded_context();
    let root = ctx.compile_str(
        "sum.cue",
        "import \"list\"\ns: {a:1, total: list.Sum([for _, v in s {v}])}",
    )?;
    let err = ctx.export_json(root).expect_err("recursive total");
    assert_eq!(ctx.stop_reason(), None);
    assert_eq!(err.diagnostics.len(), 1, "{err}");
    assert_eq!(err.diagnostics[0].path, "s.total");
    assert_eq!(
        err.diagnostics[0].msg,
        "error in call to list.Sum: error in call to list.Sum: structural cycle"
    );
    assert_eq!(err.diagnostics[0].positions, ["./sum.cue:2:17"]);
    Ok(())
}

#[test]
fn recursive_optional_schema_keeps_its_cycle_across_inline_lists() -> Result<(), Error> {
    let mut ctx = bounded_context();
    let root = ctx.compile_str(
        "schema.cue",
        "#S: matchN(1, [{n?: #S & (int | {})}])\ns: #S & {n: n: _}",
    )?;
    let err = ctx.export_json(root).expect_err("incomplete leaf");
    assert_eq!(ctx.stop_reason(), None);
    assert_eq!(err.diagnostics.len(), 1, "{err}");
    assert_eq!(err.diagnostics[0].path, "s.n.n");
    assert_eq!(err.diagnostics[0].msg, "incomplete value _");
    Ok(())
}
