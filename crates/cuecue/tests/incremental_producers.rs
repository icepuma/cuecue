//! Package-level producers can change the contributors to an existing label.
use cuecue::{Context, Loader, MemFs};

fn check_edits(edits: &[(&str, bool)]) -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = Context::new();
    let mut previous = None;
    let mut history = Vec::new();
    for &(source, expect_error) in edits {
        let mut fs = MemFs::new();
        fs.insert("input.cue", format!("package p\n{source}\nfixed: 40 + 2\n"));
        let instance = Loader::new(&fs, "").load(&[".".into()])?.remove(0);
        let mut cold = ctx.fresh();
        let fresh = cold.build(&instance)?;
        let expected = cold.export_json(fresh);
        assert_eq!(expected.is_err(), expect_error, "{source}: {expected:?}");

        if let Some((_, prior)) = history.last() {
            assert_ne!(&expected, prior, "edit had no effect: {source}");
        }
        let build = ctx.build_incremental(&instance, previous.as_ref())?;
        assert_eq!(ctx.export_json(build.value()), expected, "{source}");
        if previous.is_some() {
            assert!(
                build.reused_fields().iter().any(|name| name == "fixed"),
                "{source}: {:?}",
                build.reused_fields()
            );
        }
        history.push((build.value(), expected));
        previous = Some(build);
    }
    for (value, expected) in history {
        assert_eq!(ctx.export_json(value), expected);
    }
    Ok(())
}

#[test]
fn loop_changes_values_collides_and_moves_a_key() -> Result<(), Box<dyn std::error::Error>> {
    let source = |items: &str| {
        format!("items: [{items}]\nfor v in items {{ (v.k): v.n }}\nresult: self[\"x\"] + 1")
    };
    let initial = source(r#"{k:"x", n:1}"#);
    check_edits(&[
        (&initial, false),
        (&source(r#"{k:"x", n:3}"#), false),
        (&source(r#"{k:"x", n:3}, {k:"x", n:4}"#), true),
        (&source(r#"{k:"y", n:1}"#), true),
        (&initial, false),
    ])
}

#[test]
fn later_guard_adds_and_removes_a_conflicting_conjunct() -> Result<(), Box<dyn std::error::Error>> {
    let source = |enabled| format!("if later {{x: 2}}\nlater: {enabled}\nx: 1\nresult: x + 1");
    check_edits(&[
        (&source(false), false),
        (&source(true), true),
        (&source(false), false),
    ])
}

#[test]
fn pattern_tracks_its_bound_and_expression() -> Result<(), Box<dyn std::error::Error>> {
    let source =
        |limit, bound: &str| format!("limit: {limit}\n[=~\"^x$\"]: {bound}\nx: 7\nresult: x + 1");
    check_edits(&[
        (&source(8, "<limit"), false),
        (&source(5, "<limit"), true),
        (&source(5, "<(limit + 4)"), false),
        (&source(5, "<limit"), true),
        (&source(8, "<limit"), false),
    ])
}

// An inactive branch still reserves fields in iteration order.
#[test]
fn inactive_branch_reorders_root_iteration() -> Result<(), Box<dyn std::error::Error>> {
    let source = |key| {
        format!(
            r#"import "strings"
let S = self
if false {{{key}: 0}}
a: 1
b: 2
out: strings.Join([for k,v in S {{k}}], ",")"#
        )
    };
    check_edits(&[
        (&source("a"), false),
        (&source("b"), false),
        (&source("a"), false),
    ])
}

#[test]
fn inactive_branch_reorders_nested_iteration() -> Result<(), Box<dyn std::error::Error>> {
    let source = |key| {
        format!(
            r#"import "strings"
if false {{obj: {{{key}: 0}}}}
obj: {{a:1, b:2}}
out: strings.Join([for k,v in obj {{k}}], ",")"#
        )
    };
    check_edits(&[
        (&source("a"), false),
        (&source("b"), false),
        (&source("a"), false),
    ])
}

#[test]
fn unmatched_root_pattern_constrains_a_temporary_field() -> Result<(), Box<dyn std::error::Error>> {
    // Only the temporary unification introduces probe. No package arc matches.
    for pattern in [r#"[=~"^probe$"]: 1"#, r#"if true {[=~"^probe$"]: 1}"#] {
        let source =
            |decl: &str| format!("let S = self\n{decl}\nout: (S & {{probe: int}}).probe + 1");
        let original = source(pattern);
        let edited = source(&pattern.replace(": 1", ": 3"));
        check_edits(&[(&original, false), (&edited, false), (&original, false)])?;
    }
    Ok(())
}

#[test]
fn nested_reservations_reorder_iteration_through_aliases() -> Result<(), Box<dyn std::error::Error>>
{
    let source = |key| {
        format!(
            r#"import "strings"
if false {{ if true {{ obj: {{{key}: 0}} }} }}
obj~A: {{a:1, b:2}}
let X = A
out: strings.Join([for k,v in X {{k}}], ",")"#
        )
    };
    check_edits(&[
        (&source("a"), false),
        (&source("b"), false),
        (&source("a"), false),
    ])
}
