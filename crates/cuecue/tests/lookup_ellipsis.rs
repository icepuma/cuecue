//! Go CUE's `LookupPath` instantiates constraints without inserting a member.
use cuecue::{Context, Error, Kind, Selector::*};

#[test]
fn explicit_ellipsis_supplies_top_when_no_pattern_matches() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        r#"
open: {...}
alias: open
partial: {[=~"^a"]: int, ...}
typed: {[string]: bool, ...}
list: [...]
"#,
    )?;
    for (field, selector, expected, path) in [
        ("open", AnyString, Kind::TOP, "open.[_]"),
        ("alias", Optional("b"), Kind::TOP, "alias.b"),
        ("partial", AnyString, Kind::TOP, "partial.[_]"),
        ("partial", Required("b"), Kind::TOP, "partial.b"),
        ("partial", Optional("abc"), Kind::INT, "partial.abc"),
        ("typed", AnyString, Kind::BOOL, "typed.[_]"),
        ("typed", Optional("b"), Kind::BOOL, "typed.b"),
        ("list", AnyIndex, Kind::TOP, "list.[_]"),
    ] {
        let v = ctx
            .lookup_path(root, &[Field(field), selector])
            .expect(path);
        assert_eq!(ctx.incomplete_kind(v), expected, "{path}");
        assert_eq!(ctx.path_string(v), path);
    }
    for path in [
        "open.b",
        "alias.b",
        "partial.b",
        "partial.abc",
        "typed.b",
        "list[0]",
    ] {
        assert!(ctx.lookup(root, path).is_none(), "{path}");
    }
    Ok(())
}

#[test]
fn absent_or_restricted_ellipsis_cannot_supply_a_constraint() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        r#"
#D: {a: int}
ordinary: {}
restricted: #D & {...}
partial: {[=~"^a"]: int}
"#,
    )?;
    for field in ["ordinary", "restricted", "partial"] {
        for sel in [AnyString, Optional("b"), Required("b")] {
            assert!(
                ctx.lookup_path(root, &[Field(field), sel]).is_none(),
                "{field} {sel:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn definitions_and_hidden_constraints_keep_their_namespace() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "#A?:1, _a?:2, _#A?:3")?;
    let open = ctx.compile_str("open.cue", "{...}")?;
    let patterned = ctx.compile_str("pattern.cue", "[string]: int")?;
    let empty = ctx.compile_str("empty.cue", "{}")?;
    let input = ctx.compile_str("input.cue", "10")?;
    for (plain, optional, required, want) in [
        (
            Definition("#A"),
            OptionalDefinition("A"),
            RequiredDefinition("#A"),
            1,
        ),
        (
            Hidden("_a", "_"),
            OptionalHidden("_a", "_"),
            RequiredHidden("_a", "_"),
            2,
        ),
        (
            Hidden("_#A", "_"),
            OptionalHidden("_#A", "_"),
            RequiredHidden("_#A", "_"),
            3,
        ),
    ] {
        assert!(ctx.lookup_path(root, &[plain]).is_none());
        for selector in [optional, required] {
            let v = ctx.lookup_path_value(root, &[selector]);
            assert_eq!(ctx.int64(v)?, want);
            assert_eq!(ctx.path(v), [plain]);
            let v = ctx.lookup_path_value(open, &[selector]);
            assert_eq!(ctx.incomplete_kind(v), Kind::TOP);
            assert!(ctx.lookup_path(patterned, &[selector]).is_none());
            let filled = ctx.fill_path(empty, &[selector], input)?;
            assert!(ctx.lookup_path(filled, &[plain]).is_none());
            let v = ctx.lookup_path_value(filled, &[selector]);
            assert_eq!(ctx.int64(v)?, 10);
        }
    }
    for selector in [OptionalDefinition("_#A"), RequiredHidden("_a", "other")] {
        let v = ctx.lookup_path_value(root, &[selector]);
        assert!(!ctx.exists(v));
    }
    Ok(())
}

#[test]
fn wildcard_constraints_preserve_the_label_type() -> Result<(), Error> {
    let mut ctx = Context::new();
    let map = ctx.compile_str("map.cue", "[string]: int")?;
    let list = ctx.compile_str("list.cue", "[...bool]")?;
    for (selector, root, other, expected) in [
        (AnyString, map, list, Kind::INT),
        (AnyIndex, list, map, Kind::BOOL),
    ] {
        for sel in [selector, selector.optional(), selector.required()] {
            let v = ctx.lookup_path_value(root, &[sel]);
            assert_eq!(ctx.incomplete_kind(v), expected);
            let missing = ctx.lookup_path_value(other, &[sel]);
            assert!(!ctx.exists(missing));
            let err = ctx.export_json(missing).expect_err("wrong label type");
            let name = cuecue::Selector::format_path(&[sel]).expect("wildcard");
            assert_eq!(err.diagnostics[0].msg, format!("field not found: {name}"));
        }
    }
    Ok(())
}
