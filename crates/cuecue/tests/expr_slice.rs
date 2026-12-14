//! Go CUE v0.18.0 `TestExpr` and `TestZeroValue`.
use cuecue::{Context, Error, Kind, Op};

#[test]
fn slice_operands_preserve_omitted_bounds() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "a: [1,2,3,4,5], both: a[2:5], lo: a[2:], hi: a[:5], neither: a[:], start: a[0:]",
    )?;
    let mut zero = None;
    for (field, bounds) in [
        ("lo", [Some(2), None]),
        ("hi", [None, Some(5)]),
        ("both", [Some(2), Some(5)]),
        ("neither", [None, None]),
        ("start", [Some(0), None]),
    ] {
        let v = ctx.lookup(root, field).expect("slice");
        let (op, args) = ctx.expr(v);
        assert_eq!(op, Op::Slice);
        assert_eq!(args.len(), 3);
        assert_eq!(ctx.reference(args[0]).expect("list").path, ["a"]);
        for (&arg, bound) in args[1..].iter().zip(bounds) {
            assert_eq!(ctx.exists(arg), bound.is_some());
            if let Some(n) = bound {
                assert_eq!(ctx.int64(arg)?, n);
            } else {
                assert_eq!(*zero.get_or_insert(arg), arg);
            }
        }
    }
    let absent = zero.expect("omitted bound");
    assert_eq!(ctx.path(absent), []);
    assert_eq!(ctx.kind(absent), Kind::BOTTOM);
    assert_eq!(ctx.incomplete_kind(absent), Kind::BOTTOM);
    assert!(!ctx.is_concrete(absent));
    assert_eq!(ctx.expr(absent), (Op::None, Vec::new()));
    assert_eq!(ctx.eval(absent), absent);
    assert_eq!(ctx.export_json(absent)?, "null");
    Ok(())
}
