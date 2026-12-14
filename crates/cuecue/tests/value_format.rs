//! CUE expression formatting compared with Go CUE v0.18.0.
use cuecue::{Context, Error, ValueFormat};

#[test]
fn values_and_definitions() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (source, normal, final_value, definition) in [
        (
            "a:*1|2, b:[1,...int]",
            "{\n\ta: *1 | 2\n\tb: [1, ...int]\n}",
            "{\n\ta: 1\n\tb: [1]\n}",
            "a: *1 | 2\nb: [1, ...int]",
        ),
        ("*1|*2|int", "*1 | *2 | int", "1 | 2", "*1 | *2 | int"),
        (
            "\"matchN\": matchN",
            "{matchN: __matchN}",
            "{matchN: __matchN}",
            "matchN: __matchN",
        ),
        (
            "import \"strings\"\na: strings.Contains(\"foo\")",
            "{a: strings.Contains(\"foo\")}",
            "{a: strings.Contains(\"foo\")}",
            "import \"strings\"\n\na: strings.Contains(\"foo\")",
        ),
        (
            "a:1,a:2",
            "_|_ // a: conflicting values 2 and 1",
            "_|_ // a: conflicting values 2 and 1",
            "a: _|_ // conflicting values 2 and 1",
        ),
    ] {
        let v = ctx.compile_str_with("in.cue", source, cuecue::CompileOptions::default())?;
        assert_eq!(ctx.format(v), normal);
        for (alternate, expected) in [(false, final_value), (true, definition)] {
            let opts = ValueFormat {
                alternate,
                plus: true,
                ..ValueFormat::default()
            };
            assert_eq!(ctx.format_with(v, opts), expected.as_bytes(), "{source}");
        }
    }
    Ok(())
}

#[test]
fn documentation_and_attributes() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (source, verb, alternate, expected) in [
        (
            "// Hello\na: 2 @foo()",
            'c',
            false,
            "{\n\t// Hello\n\ta: 2\n}",
        ),
        (
            "// Hello\na: 2 @foo()",
            'a',
            false,
            "{\n\t// Hello\n\ta: 2 @foo()\n}",
        ),
        ("@foo()\na:2,_#X:3", 'a', false, "{@foo(), a: 2, _#X: 3}"),
        ("@foo()\na:2,_#X:3", 'v', true, "a:   2\n_#X: 3"),
    ] {
        let v = ctx.compile_str("in.cue", source)?;
        let opts = ValueFormat {
            verb,
            alternate,
            ..ValueFormat::default()
        };
        assert_eq!(ctx.format_with(v, opts), expected.as_bytes());
    }
    Ok(())
}

#[test]
fn indent_multiline_literals() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str(
        "in.cue",
        "a: {\n b: \"\"\"\n  foo\n  bar\n  \"\"\"\n c: int\n}",
    )?;
    for (width, precision, expected) in [
        (
            3,
            1,
            "   {\n    a: {\n     b: \"\"\"\n      foo\n      bar\n      \"\"\"\n     c: int\n    }\n   }",
        ),
        (0, 0, "{\na: {\nb: \"\"\"\nfoo\nbar\n\"\"\"\nc: int\n}\n}"),
    ] {
        let opts = ValueFormat {
            width: Some(width),
            precision: Some(precision),
            ..ValueFormat::default()
        };
        assert_eq!(ctx.format_with(v, opts), expected.as_bytes());
    }
    Ok(())
}
