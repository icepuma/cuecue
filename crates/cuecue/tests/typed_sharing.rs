//! Sharing a final reference with a union of closed definitions.
use cuecue::{Context, Error};

fn export(source: &str) -> Result<(String, i64), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", source)?;
    let json = ctx.export_json(root)?;
    Ok((json, ctx.stats().disjuncts))
}

#[test]
fn closed_member_excludes_the_other_alternatives() -> Result<(), Error> {
    let src = r#"
#File: {path: string, inputs?: [...#Entry]}
#Link: {url: string}
#Entry: #Link | #File
items: [string]: (#File | #Link)
items: {
    a: {path: "a"}
    b: {path: "b", inputs: [a]}
    c: {path: "c", inputs: [b, a]}
}
"#;
    let named = export(&src.replace("(#File | #Link)", "#Entry"))?;
    assert_eq!(export(src)?, named);
    Ok(())
}

#[test]
fn incompatible_definition_must_still_reject_a_reference() {
    let src = r#"
#File: {path: string}
#Restricted: {path: "allowed"}
#Link: {url: string}
#Entry: #Restricted | #Link
item: #File | #Link
item: path: "denied"
out: [item] & [...#Entry]
"#;
    assert!(export(src).is_err());
}

#[test]
fn overlapping_alternatives_still_have_to_be_evaluated() -> Result<(), Error> {
    let src = r#"
#File: {path: string}
#Link: {url: string}
#Also: {path: string}
#Entry: #File | #Also
item: #File | #Link
item: path: "a"
out: [item] & [...#Entry]
"#;
    let (json, choices) = export(src)?;
    assert_eq!(json, r#"{"item":{"path":"a"},"out":[{"path":"a"}]}"#);
    assert!(choices > export(&src.replace("#File | #Also", "#File | #Link"))?.1);
    Ok(())
}

#[test]
fn incomplete_data_retains_both_diagnostic_paths() {
    for (fields, data, missing) in [
        ("path: string", "path: string", "path"),
        ("path: string", "path: x.path", "path"),
        ("path: string, n!: int", "path: \"ok\"", "n"),
        ("path: string, n: {i!: int}", "path: \"ok\", n: {}", "n.i"),
    ] {
        let src = format!(
            "#A: {{{fields}}}\n#B: {{url: string}}\n#N: #A | #B\nx: #A | #B\nx: {{{data}}}\nout: [x] & [...#N]"
        );
        let err = export(&src).expect_err("incomplete data");
        for prefix in ["out.0", "x"] {
            let path = format!("{prefix}.{missing}");
            assert!(err.diagnostics.iter().any(|d| d.path == path), "{err}");
        }
    }
}

#[test]
fn replay_when_fields_have_different_orders() -> Result<(), Error> {
    let src = r#"
#A: {name: string, path: string}
#B: {url: string}
#N: #A | #B
x: #A | #B
x: {path: "ok", name: "na"}
out: [x] & [...#N]
"#;
    assert_eq!(
        export(src)?.0,
        r#"{"x":{"name":"na","path":"ok"},"out":[{"path":"ok","name":"na"}]}"#
    );
    Ok(())
}

#[test]
fn open_pattern_and_default_alternatives_can_change_the_result() {
    let src = r#"
#A: {path: string}
#B: {url: string}
#N: #A | #B
x: #A | #B
x: {path: "ok"}
out: [x] & [...#N]
"#;
    let opened = src
        .replace("x: #A | #B", "x: (#A | #B)...")
        .replace("path: \"ok\"", "path: \"ok\", extra: 1");
    assert!(
        export(&opened)
            .expect_err("must re-close")
            .to_string()
            .contains("out.0.extra: field not allowed")
    );
    let pattern = src.replace("#N: #A | #B", "#P: {[string]: string}\n#N: #A | #P");
    assert!(export(&pattern).expect_err("ambiguous").is_incomplete());
    for variant in [
        src.replace("#N: #A | #B", "#N: *#A | #B"),
        src.replace("#N: #A | #B", "#P: {...}\n#N: #A | #P"),
    ] {
        assert_eq!(export(&variant).expect("concrete value").1, 10);
    }
}
