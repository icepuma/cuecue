//! Results from Go CUE v0.18.0, Value.Float with big.Float.Text('b', 0).
use cuecue::{Context, Error};

#[test]
fn binary_precision_and_rounding() -> Result<(), Error> {
    let mut ctx = Context::new();
    for (input, precision, significand, exponent) in [
        ("0", 0, "0", 0),
        ("-0.0", 100, "0", 0),
        ("2.5", 2, "2", 0),
        ("3.5", 2, "2", 1),
        ("*3 | 4", 2, "3", 0),
        ("0.1", 0, "14757395258967641293", -67),
        ("-0.3", 64, "-11068046444225730970", -65),
        ("0.1", 100, "1014120480182583521197362564301", -103),
        ("1e-500", 100, "649818944809614625777636361118", -1760),
        ("-1e500", 100, "-1236450596811850795381889214521", 1561),
    ] {
        let v = ctx.compile_str("in.cue", input)?;
        let (m, e) = ctx.float(v, precision)?;
        assert_eq!(m.to_string(), significand, "{input}");
        assert_eq!(e, exponent, "{input}");
    }
    for (input, message) in [
        ("int", "non-concrete value int"),
        ("null", "cannot use value null (type null) as number"),
    ] {
        let v = ctx.compile_str("in.cue", input)?;
        let err = ctx.float(v, 0).expect_err("not a concrete number");
        assert_eq!(err.diagnostics[0].msg, message);
    }
    Ok(())
}
