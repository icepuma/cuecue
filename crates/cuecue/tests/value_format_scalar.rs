//! Scalar cases from Go CUE v0.18.0 `TestFormat` and `fmt.Sprintf` comparisons.
use cuecue::{Context, Error, ValueFormat};

#[test]
fn scalar_verbs() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (source, verb, expected) in [
        ("12 + 14", 'd', "26"),
        ("12 + 14", 'o', "32"),
        ("12 + 14", 'O', "0o32"),
        ("12 + 14", 'x', "1a"),
        ("12 + 14", 'X', "1A"),
        ("12 + 14", 'q', "\"26\""),
        ("-26", 'U', "%!U(big.Int=-26)"),
        ("12.2 + 14.4", 'e', "2.66e+1"),
        ("12.2 + 14.4", 'g', "26.6"),
        ("12.2 + 14.4", 'G', "26.6"),
        ("26.50", 'x', "%!x(*apd.Decimal=26.50)"),
        ("-0.00", 'f', "0.00"),
        ("import \"math\"\nmath.Log(0)", 'd', "-0"),
        ("import \"math\"\nmath.Log(0)", 'f', "-Infinity"),
        ("\"string\"", 's', "string"),
        ("\"string\"", 'x', "737472696e67"),
        ("\"string\"", 'X', "737472696E67"),
        ("\"\"\"\n  foo\n  bar\n  \"\"\"", 's', "foo\nbar"),
        ("'''\n  foo\n  bar\n  '''", 'q', "\"foo\\nbar\""),
        // Hex checks the kind before selecting a default. Unsupported verbs
        // also print the CUE expression, even when a default is available.
        ("*26 | int", 'x', "*26 | int"),
        ("*26 | int", 'b', "*26 | int"),
        ("*26 | int", 'F', "*26 | int"),
        ("*26 | int", 'f', "26"),
        ("*26 | int", 'q', "\"26\""),
    ] {
        let v = ctx.compile_str("in.cue", source)?;
        let opts = ValueFormat {
            verb,
            ..ValueFormat::default()
        };
        assert_eq!(
            ctx.format_with(v, opts),
            expected.as_bytes(),
            "%{verb} {source}"
        );
    }
    Ok(())
}

#[test]
fn numeric_sign_prefix_and_padding() -> Result<(), Error> {
    let mut ctx = Context::new();
    let default = ValueFormat::default();
    for (source, opts, expected) in [
        (
            "-26",
            ValueFormat {
                verb: 'x',
                alternate: true,
                zero: true,
                width: Some(8),
                ..default
            },
            "-0x0001a",
        ),
        (
            "-26",
            ValueFormat {
                verb: 'd',
                zero: true,
                width: Some(8),
                precision: Some(4),
                ..default
            },
            "   -0026",
        ),
        (
            "26",
            ValueFormat {
                verb: 'd',
                left: true,
                space: true,
                width: Some(6),
                ..default
            },
            " 26   ",
        ),
        (
            "0",
            ValueFormat {
                verb: 'o',
                alternate: true,
                ..default
            },
            "00",
        ),
        (
            "0",
            ValueFormat {
                verb: 'd',
                plus: true,
                precision: Some(0),
                ..default
            },
            "",
        ),
        (
            "26.50",
            ValueFormat {
                verb: 'f',
                plus: true,
                zero: true,
                width: Some(7),
                precision: Some(1),
                ..default
            },
            "+026.50",
        ),
        (
            "12.2 + 14.4",
            ValueFormat {
                verb: 'E',
                width: Some(8),
                zero: true,
                ..default
            },
            "02.66E+1",
        ),
    ] {
        let v = ctx.compile_str("in.cue", source)?;
        assert_eq!(
            ctx.format_with(v, opts),
            expected.as_bytes(),
            "{opts:?} {source}"
        );
    }
    Ok(())
}

#[test]
fn byte_verbs_preserve_invalid_utf8_and_ignore_padding() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("in.cue", r"'\xff\x00'")?;
    for (verb, expected) in [
        ('s', b"\xff\x00".as_slice()),
        ('q', br#""\xff\x00""#),
        ('x', b"ff00"),
        ('X', b"FF00"),
    ] {
        let opts = ValueFormat {
            verb,
            alternate: true,
            width: Some(12),
            precision: Some(1),
            ..ValueFormat::default()
        };
        assert_eq!(ctx.format_with(v, opts), expected, "%{verb}");
    }
    Ok(())
}
