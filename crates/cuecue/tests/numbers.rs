use cuecue::{Context, Error};
use std::cmp::Ordering::{Equal, Greater, Less};

#[test]
fn integer_ranges() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (input, signed, unsigned) in [
        ("-9223372036854775809", (i64::MIN, Greater), (0, Greater)),
        ("-9223372036854775808", (i64::MIN, Equal), (0, Greater)),
        ("-0", (0, Equal), (0, Equal)),
        (
            "9223372036854775807",
            (i64::MAX, Equal),
            (9_223_372_036_854_775_807, Equal),
        ),
        (
            "9223372036854775808",
            (i64::MAX, Less),
            (9_223_372_036_854_775_808, Equal),
        ),
        ("18446744073709551615", (i64::MAX, Less), (u64::MAX, Equal)),
        ("18446744073709551616", (i64::MAX, Less), (u64::MAX, Less)),
        ("1 | *2", (2, Equal), (2, Equal)),
    ] {
        let v = ctx.compile_str("test.cue", input)?;
        assert_eq!(ctx.int64_with_range(v)?, signed, "{input}");
        assert_eq!(ctx.uint64_with_range(v)?, unsigned, "{input}");
        assert_eq!(ctx.int64(v).ok(), (signed.1 == Equal).then_some(signed.0));
        assert_eq!(
            ctx.uint64(v).ok(),
            (unsigned.1 == Equal).then_some(unsigned.0)
        );
    }
    Ok(())
}

#[test]
fn exact_decimal_selects_defaults_and_keeps_scale() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (input, expected, exponent) in [
        ("*1.2300 | number", "1.2300", -4),
        ("-0.00", "0.00", -2),
        ("-1 * 0.00", "-0.00", -2),
        ("18446744073709551616", "18446744073709551616", 0),
    ] {
        let v = ctx.compile_str("test.cue", input)?;
        let d = ctx.decimal(v)?;
        assert_eq!(d.to_string(), expected);
        assert_eq!(d.exponent(), exponent);
    }
    for input in ["number", "false"] {
        let v = ctx.compile_str("test.cue", input)?;
        assert!(ctx.decimal(v).is_err());
    }
    Ok(())
}

#[test]
fn decimal_ranges() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (input, expected, direction) in [
        ("-0.0", 0.0, Equal),
        ("0.1", 0.1, Equal),
        ("-1e-500", -0.0, Greater),
        ("4.94e-324", 0.0, Less),
        ("5e-324", f64::from_bits(1), Equal),
        ("1.7976931348623157e308", f64::MAX, Equal),
        ("1.79769313486231571e308", f64::INFINITY, Greater),
        ("-1e400", f64::NEG_INFINITY, Less),
    ] {
        let v = ctx.compile_str("test.cue", input)?;
        let (actual, status) = ctx.float64_with_range(v)?;
        assert_eq!(
            (actual.to_bits(), status),
            (expected.to_bits(), direction),
            "{input}"
        );
        match direction {
            Equal => assert_eq!(ctx.float64(v)?.to_bits(), expected.to_bits()),
            Greater => assert_eq!(
                ctx.float64(v)
                    .expect_err("conversion must fail")
                    .diagnostics[0]
                    .msg,
                "value was rounded up"
            ),
            Less => assert_eq!(
                ctx.float64(v)
                    .expect_err("conversion must fail")
                    .diagnostics[0]
                    .msg,
                "value was rounded down"
            ),
        }
    }
    Ok(())
}

#[test]
fn precision_and_format() -> Result<(), Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("test.cue", "-2.00")?;
    let (mant, exp) = ctx.mant_exp(v)?;
    assert_eq!((mant.to_string(), exp), ("-200".into(), -2));
    let mut text = b"a=".to_vec();
    ctx.append_float(v, &mut text, b'e', 0)?;
    assert_eq!(text, b"a=-2.00e+0");
    ctx.append_float(v, &mut text, 0xff, 0)?;
    assert_eq!(text, b"a=-2.00e+0%\xff");
    let mut bytes = vec![0xff];
    assert!(ctx.append_int(v, &mut bytes, 10).is_err());
    let v = ctx.compile_str("test.cue", "18446744073709551616")?;
    ctx.append_int(v, &mut bytes, 16)?;
    assert_eq!(bytes, b"\xff10000000000000000");
    Ok(())
}

#[test]
fn conversion_errors() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (input, msg) in [
        ("1.0", "cannot use value 1.0 (type float) as int"),
        ("null", "cannot use value null (type null) as int"),
        ("1|2", "non-concrete value int"),
        ("int", "non-concrete value int"),
        ("9223372036854775808", "value was rounded down"),
        ("-9223372036854775809", "value was rounded up"),
    ] {
        let v = ctx.compile_str("test.cue", &format!("a: {input}"))?;
        let a = ctx.lookup(v, "a").expect("field a");
        let err = ctx.int64(a).expect_err("conversion must fail");
        assert_eq!(err.diagnostics[0].msg, msg, "{input}");
        let task_error = ctx.value_int64(a).expect_err("conversion must fail");
        assert_eq!(ctx.task_error(&task_error), err);
    }
    Ok(())
}

#[test]
fn negation_keeps_number_kinds_and_evaluated_json_and_yaml() -> Result<(), Error> {
    let mut ctx = Context::new();
    let value = ctx.compile_str(
        "numbers.cue",
        r#"import "encoding/yaml"
a: [0,-0,-0.0,-0e2,-0x0,-(-1),-(-1.50),-0x11,-1.50]
b: yaml.Marshal(a)"#,
    )?;
    assert_eq!(
        ctx.export_json(value)?,
        r#"{"a":[0,0,0.0,0E+2,0,1,1.50,-17,-1.50],"b":"- 0\n- 0\n- 0.0\n- 0E+2\n- 0\n- 1\n- 1.50\n- -17\n- -1.50\n"}"#
    );
    for index in 0..9 {
        let n = ctx.lookup(value, &format!("a[{index}]")).expect("number");
        let kind = if matches!(index, 2 | 3 | 6 | 8) {
            cuecue::Kind::FLOAT
        } else {
            cuecue::Kind::INT
        };
        assert_eq!(ctx.kind(n), kind, "index {index}");
    }
    Ok(())
}

#[test]
fn negation_keeps_the_unsigned_operand() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (source, operand) in [
        ("-26", "26"),
        ("-0xFF", "255"),
        ("-(3K)", "3000"),
        ("-1.50", "1.50"),
    ] {
        let v = ctx.compile_str("sign.cue", source)?;
        let (op, args) = ctx.expr(v);
        assert_eq!(op, cuecue::Op::Subtract, "{source}");
        assert_eq!(args.len(), 1);
        assert_eq!(ctx.export_json(args[0])?, operand, "{source}");
    }
    Ok(())
}
