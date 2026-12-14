//! Go CUE's cue.Label on parsed fields and literal expressions.
use cuecue::syntax::{Decl, FileId, parse_expr, parse_file};
use cuecue::{Error, Path, Selector};

fn field_path(src: &str) -> Result<Path, Error> {
    let parsed = parse_file(src, FileId(0));
    assert!(
        parsed.diagnostics.is_empty(),
        "{src}: {:?}",
        parsed.diagnostics
    );
    let ast = &parsed.ast;
    let [Decl::Field(field)] = &ast[ast.file.decls] else {
        unreachable!("expected one field in {src}");
    };
    Path::from_label(ast, src, field)
}

#[test]
fn labels_retain_their_kind_without_field_markers() -> Result<(), Error> {
    for (src, selector) in [
        ("x?: 1", Selector::Field("x")),
        ("x!: 1", Selector::Field("x")),
        ("x~X: 1", Selector::Field("x")),
        ("if: 1", Selector::Field("if")),
        ("#x: 1", Selector::Definition("#x")),
        (r##""#x": 1"##, Selector::Field("#x")),
        (r#""_x": 1"#, Selector::Field("_x")),
        (r#""a\u002eb": 1"#, Selector::Field("a.b")),
    ] {
        assert_eq!(field_path(src)?.selectors(), [selector], "{src}");
    }
    Ok(())
}

#[test]
fn invalid_field_labels_report_the_go_diagnostic() {
    for (src, message) in [
        ("null: 1", "invalid literal null"),
        ("true: 1", "invalid literal true"),
        ("false: 1", "invalid literal false"),
        ("'x': 1", "invalid string index 'x'"),
        ("(key): 1", "invalid label (key) "),
        ("[string]: 1", "invalid label [string] "),
        (r#""\(key)": 1"#, r#"invalid label "\(key)" "#),
        ("@version(v0.17.0)\nX = x: 1", "invalid label X=x "),
        (
            "@version(v0.17.0)\n[X=string]: 1",
            "invalid label [X=string] ",
        ),
        (
            "_x: 1",
            "invalid path: hidden label _x not allowed; use Hid to construct a selector for hidden fields",
        ),
        (
            "_#x: 1",
            "invalid path: hidden label _#x not allowed; use Hid to construct a selector for hidden fields",
        ),
    ] {
        assert_eq!(
            field_path(src).expect_err("invalid label").to_string(),
            message,
            "{src}"
        );
    }
}

#[test]
fn label_expressions_are_single_selectors() -> Result<(), Error> {
    let path = |src: &str| {
        let parsed = parse_expr(src, FileId(0));
        assert!(parsed.diagnostics.is_empty(), "{src}");
        let ast = &parsed.ast;
        let [Decl::Embed(id)] = ast[ast.file.decls] else {
            unreachable!("expected one expression in {src}");
        };
        Path::from_label_expr(ast, src, id)
    };
    assert_eq!(path("0x10")?.selectors(), [Selector::Index(16)]);
    assert_eq!(path(r#""16""#)?.selectors(), [Selector::Field("16")]);
    for (src, message) in [
        ("1.5", "invalid literal 1.5"),
        ("a.b", "invalid label a.b "),
        ("[2]", "invalid label [2] "),
        (
            "268435455",
            "int label out of range (268435455 not >=0 and <= 268435454)",
        ),
    ] {
        assert_eq!(path(src).expect_err("invalid label").to_string(), message);
    }
    Ok(())
}
