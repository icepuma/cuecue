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
