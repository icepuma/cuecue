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

#[test]
fn evaluated_constraints_keep_only_unresolved_checks() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "a: uint8 & 1, b: 1 & >2, c: matchN(1,[int]) & >2 & <5",
    )?;
    for name in ["a", "b"] {
        let v = ctx.lookup(root, name).expect("declared field");
        assert_eq!(ctx.eval_expr(v), (Op::None, vec![v]));
    }
    let v = ctx.lookup(root, "c").expect("validator");
    let (op, args) = ctx.eval_expr(v);
    assert_eq!(op, Op::And);
    assert_eq!(
        args.into_iter().map(|a| ctx.expr(a).0).collect::<Vec<_>>(),
        [Op::Greater, Op::Less, Op::Call]
    );
    Ok(())
}

#[test]
fn predeclared_ranges_are_single_conjunctions() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "a: uint8, b: float32, c: {int32}, d: (int & >=0) & <=255",
    )?;
    for (name, ops) in [
        ("a", &[Op::None, Op::GreaterEqual, Op::LessEqual][..]),
        ("b", &[Op::GreaterEqual, Op::LessEqual]),
        ("c", &[Op::None]),
        ("d", &[Op::And, Op::LessEqual]),
    ] {
        let v = ctx.lookup(root, name).expect("declared field");
        let (op, args) = ctx.expr(v);
        assert_eq!(op, if name == "c" { Op::None } else { Op::And });
        assert_eq!(
            args.into_iter().map(|a| ctx.expr(a).0).collect::<Vec<_>>(),
            ops,
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn failed_collections_and_scope_links_have_distinct_operands() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "a: [1/0][0], b: {x:_|_}.x, c: a, d: and([1,_|_]), e: or([1,_|_])",
    )?;
    for (name, op, kind, concrete) in [
        ("a", Op::Index, Kind::BOTTOM, true),
        ("b", Op::Selector, Kind::BOTTOM, true),
        ("c", Op::Selector, Kind::TOP, false),
        ("d", Op::None, Kind::TOP, false),
        ("e", Op::None, Kind::BOTTOM, false),
    ] {
        let v = ctx.lookup(root, name).expect("declared field");
        let (actual, args) = ctx.expr(v);
        assert_eq!(actual, op, "{name}");
        assert_eq!(ctx.incomplete_kind(args[0]), kind, "{name}");
        assert_eq!(ctx.is_concrete(args[0]), concrete, "{name}");
        assert_eq!(ctx.incomplete_kind(args[0]), kind, "{name}");
    }
    Ok(())
}

#[test]
fn comparing_validator_arguments_does_not_evaluate_list_members() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "
        same: or([matchN(1,[string]), matchN(1,[int])])
        longer: matchN(1,[string]) | matchN(1,[int,int])
        count: matchN(1,[string]) | matchN(2,[int])
    ",
    )?;
    for (name, op) in [("same", Op::Call), ("longer", Op::Or), ("count", Op::Or)] {
        let v = ctx.lookup(root, name).expect("declared field");
        assert_eq!(ctx.eval_expr(v).0, op, "{name}");
    }
    Ok(())
}

#[test]
fn incomplete_kind_uses_surviving_alternatives() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a: int | [1/0], b: {x: {}.n} | 1, c: [1/0,...]")?;
    for name in ["a", "b"] {
        let v = ctx.lookup(root, name).expect("choice");
        assert_eq!(ctx.incomplete_kind(v), Kind::INT);
        assert_eq!(ctx.expr(v).0, Op::Or);
        let (op, args) = ctx.eval_expr(v);
        assert_eq!(op, Op::None);
        assert_eq!(ctx.incomplete_kind(args[0]), Kind::INT);
    }
    let list = ctx.lookup(root, "c").expect("failed list");
    assert_eq!(ctx.default(list), None);
    Ok(())
}

#[test]
fn evaluated_choices_compare_the_data_in_each_default() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "in.cue",
        "
        a: *[...int] | []
        b: *[1,...int] | [int]
        c: *{x:1} | {x:1,y?:int}
        d: *{x:1,y?:int} | {...}
    ",
    )?;
    for (name, expected) in [
        ("a", Op::None),
        ("b", Op::None),
        ("c", Op::None),
        ("d", Op::Or),
    ] {
        let v = ctx.lookup(root, name).expect("choice");
        assert_eq!(ctx.expr(v).0, Op::Or, "{name}");
        let data = ctx.eval(v);
        assert_eq!(ctx.expr(data).0, expected, "{name}");
        assert_eq!(ctx.eval_expr(v).0, expected, "{name}");
    }
    Ok(())
}
