//! Cases checked with cue.Value.Fields(cue.Patterns(true)) in Go v0.18.0.
use cuecue::{Context, Error, PrintOptions, Selector};

#[test]
fn patterns_keep_source_order_and_merge_equal_filters() -> Result<(), Error> {
    let cases: &[(&str, &[(&str, &str)])] = &[
        ("{...}", &[]),
        ("[1, 2]", &[]),
        ("[..._|_]", &[]),
        (
            "[1,...int] & [...number] & [1,...>0]",
            &[("[>=1]", "int & >0"), ("[>=0]", "number")],
        ),
        ("{[>=0]: int, [...>0]}", &[("[>=0]", "int & >0")]),
        (
            r#"{[=~"x"]:bool,[=~"y"]:int}"#,
            &[(r#"[=~"x"]"#, "bool"), (r#"[=~"y"]"#, "int")],
        ),
        (
            "{[int]:bool, [>0]:string}",
            &[("[int]", "bool"), ("[>0]", "string")],
        ),
        ("{[string]:1, [string]:1}", &[("[string]", "1")]),
        ("[...int] & [...]", &[("[>=0]", "int")]),
        ("[...]", &[("[>=0]", "_")]),
        ("[1,...int] & [1,2]", &[("[>=1]", "int")]),
        ("[...int] & [...>0]", &[("[>=0]", "int & >0")]),
        (
            "[_, ...string] & [...string]",
            &[("[>=1]", "string"), ("[>=0]", "string")],
        ),
        ("{[...],[int]:int}", &[("[>=0]", "_"), ("[int]", "int")]),
        (
            "{[int]:int,[...string]}",
            &[("[int]", "int"), ("[>=0]", "string")],
        ),
        ("{[string]:int,[string]:>3}", &[("[string]", "int & >3")]),
        (
            r#"{[=~"^a"]:int,[!~"^a"]:string}"#,
            &[(r#"[=~"^a"]"#, "int"), (r#"[!~"^a"]"#, "string")],
        ),
        (r#"{["one"|"two"]:int}"#, &[(r#"["one" | "two"]"#, "int")]),
    ];
    let mut ctx = Context::new();
    let mut opts = PrintOptions::default();
    opts.schema = true;
    for &(src, expected) in cases {
        let v = ctx.compile_str("patterns.cue", &format!("x: {src}"))?;
        let x = ctx.lookup(v, "x").expect("x");
        let fields = ctx.pattern_fields(x);
        assert_eq!(fields.len(), expected.len(), "{src}");
        for (f, &(label, value)) in fields.iter().zip(expected) {
            assert_eq!(ctx.path_string(f.filter), "x", "{src}");
            assert_eq!(ctx.path_string(f.value), "x", "{src}");
            assert_eq!(
                Selector::format_path(&[f.selector()]).as_deref(),
                Some(label),
                "{src}"
            );
            assert_eq!(ctx.print(f.value, &opts).trim(), value, "{src}");
            assert_eq!(f.is_index(), ctx.list_info(x).is_some());
            assert!(ctx.lookup_path(x, &[f.selector()]).is_none());
            assert!(ctx.fill_path(x, &[f.selector()], v).is_err());
        }
    }
    Ok(())
}

#[test]
fn patterns_follow_a_unique_default_at_the_original_path() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (src, labels) in [
        ("*{[string]:int} | false", &["[string]"][..]),
        ("*[...int] | false", &["[>=0]"][..]),
        ("{[string]:int} | false", &[][..]),
        ("*[1,...int] | [2,...int]", &["[>=1]"][..]),
        ("*{[string]:int}|*{[int]:int}", &[][..]),
    ] {
        let v = ctx.compile_str("default.cue", &format!("x: {src}"))?;
        let x = ctx.lookup(v, "x").expect("x");
        let fields = ctx.pattern_fields(x);
        assert_eq!(fields.len(), labels.len(), "{src}");
        for (f, label) in fields.iter().zip(labels) {
            assert_eq!(ctx.path_string(f.filter), "x");
            assert_eq!(ctx.path_string(f.value), "x");
            assert!(!f.is_index());
            assert_eq!(
                Selector::format_path(&[f.selector()]).as_deref(),
                Some(*label)
            );
        }
    }
    Ok(())
}

#[test]
fn lookup_matches_numeric_filters_at_the_selected_index() -> Result<(), Error> {
    use Selector::{AnyIndex, OptionalIndex, RequiredIndex};
    let mut ctx = Context::new();
    let mut opts = PrintOptions::default();
    opts.schema = true;
    for (src, expected) in [
        ("{[...],[int]: int}", ["int", "int", "int", "int"]),
        ("{[...], [>=3]: >0}", [">0", "_", "_", ">0"]),
        ("{[...], [<3]: >0}", ["_", ">0", ">0", "_"]),
        (
            "{[1,...int], [>1]: <5}",
            ["int & <5", "1", "int & <5", "int & <5"],
        ),
        ("{[...], [string]: bool}", ["_", "_", "_", "_"]),
        ("{[...], [0|1]: 42}", ["_", "42", "_", "_"]),
        ("{[...], [_]: 7}", ["7", "7", "7", "7"]),
    ] {
        let v = ctx.compile_str("index.cue", src)?;
        let selectors = [
            AnyIndex,
            OptionalIndex(0),
            OptionalIndex(2),
            RequiredIndex(3),
        ];
        for (sel, want) in selectors.into_iter().zip(expected) {
            let item = ctx.lookup_path_value(v, &[sel]);
            assert_eq!(ctx.print(item, &opts).trim(), want, "{src} {sel:?}");
        }
    }
    Ok(())
}

#[test]
fn list_conflicts_follow_pattern_order() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (src, order) in [
        ("x: {[...1], [int]:2} & [_]", "2 and 1"),
        ("x: {[int]:2, [...1]} & [_]", "1 and 2"),
        ("a: [...1], x: {a,[int]:2} & [_]", "1 and 2"),
    ] {
        let v = ctx.compile_str("order.cue", src)?;
        let err = ctx.export_json(v).expect_err("conflicting constraints");
        assert_eq!(
            err.diagnostics[0].msg,
            format!("conflicting values {order}"),
            "{src}"
        );
    }
    Ok(())
}

#[test]
fn string_wildcard_checks_all_alternatives() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (filter, matches) in [
        ("string|int", true),
        ("string|1", true),
        ("string|>0", true),
        ("string|bytes", true),
        ("string|bool", true),
        (r#"=~"^x"|int"#, false),
        (r#"string & !="a""#, false),
    ] {
        let v = ctx.compile_str("filter.cue", &format!("[{filter}]: int"))?;
        assert_eq!(ctx.any_field(v).is_some(), matches, "{filter}");
        let x = ctx.lookup_path_value(v, &[Selector::Optional("x")]);
        assert_eq!(ctx.incomplete_kind(x), cuecue::Kind::INT);
    }
    Ok(())
}
