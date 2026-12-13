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
