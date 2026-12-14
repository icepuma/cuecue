//! Go CUE's `TestUnifyMissingValues` and the zero operand rules for `UnifyAccept`.
use cuecue::{Context, Error};

#[test]
fn zero_and_repeated_values_keep_the_first_operand() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a: {x: 1}, b: {y: 2}, list: [0], s: list[:]")?;
    let a = ctx.lookup(root, "a").expect("a");
    let b = ctx.lookup(root, "b").expect("b");
    let s = ctx.lookup(root, "s").expect("s");
    let zero = ctx.unify(&[]);
    assert_eq!(ctx.expr(s).1[1], zero);
    assert!(!ctx.exists(zero));
    let err = ctx.value_err(zero).expect("zero has no value");
    let diagnostic = &ctx.task_error(&err).diagnostics[0];
    assert_eq!(diagnostic.msg, "undefined value");
    assert!(diagnostic.incomplete);
    assert_eq!(diagnostic.path, "");
    assert!(!ctx.equals(zero, zero));
    assert!(!ctx.equals(zero, a));
    assert!(!ctx.equals(a, zero));
    assert_eq!(ctx.unify(&[zero, zero]), zero);
    assert_eq!(ctx.unify(&[a]), a);
    assert_eq!(ctx.unify(&[a, a, a]), a);
    assert_eq!(ctx.unify(&[zero, a, zero, a]), a);
    assert_eq!(ctx.unify_at(a, zero), a);
    assert_eq!(ctx.unify_at(zero, a), a);
    assert_eq!(ctx.unify_at(a, a), a);
    for values in [&[zero, a, b], &[a, b, b], &[a, b, a]] {
        let v = ctx.unify(values);
        assert_eq!(ctx.export_json(v)?, r#"{"x":1,"y":2}"#);
        assert_eq!(ctx.path_string(v), "a");
    }
    Ok(())
}

#[test]
fn unify_accept_returns_the_nonzero_operand_before_checking_fields() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "def: {x: {a: 1}}, alias: def, empty: close({})")?;
    let x = ctx.lookup(root, "alias.x").expect("alias.x");
    let empty = ctx.lookup(root, "empty").expect("empty");
    let zero = ctx.unify(&[]);
    assert_eq!(ctx.unify_accept(zero, zero, zero), zero);
    for accept in [empty, zero] {
        assert_eq!(ctx.unify_accept(x, zero, accept), x);
        assert_eq!(ctx.unify_accept(zero, x, accept), x);
    }
    assert_eq!(ctx.unify(&[zero, x, x]), x);
    let open = ctx.compile_str("open.cue", "{}")?;
    for v in [
        ctx.unify(&[zero, x, open]),
        ctx.unify_at(x, open),
        ctx.unify_accept(x, open, open),
    ] {
        assert_eq!(ctx.path_string(v), "alias.x");
    }
    Ok(())
}

#[test]
#[should_panic(expected = "accept must exist")]
fn unify_accept_requires_a_nonzero_accept_for_two_operands() {
    let mut ctx = Context::new();
    let v = ctx.compile_str("in.cue", "1").expect("value");
    let zero = ctx.unify(&[]);
    ctx.unify_accept(v, v, zero);
}

#[test]
fn variadic_and_chained_unification_agree() -> Result<(), Error> {
    for (sources, json) in [
        (
            &["a:int, b:string", "a:1", r#"b:"foo""#, "c:true"][..],
            Some(r#"{"a":1,"b":"foo","c":true}"#),
        ),
        (&["a:int", "a:1", "a:2"], None),
        (
            &["close({a:int, b:int})", "a:1", "b:2"],
            Some(r#"{"a":1,"b":2}"#),
        ),
        (&["close({a:int})", "a:1", "b:2"], None),
        (&["a:1", "close({a:int})", "b:2"], None),
        (
            &["#D, #D:d:f:int", "d:f:1", "d:f:<10"],
            Some(r#"{"d":{"f":1}}"#),
        ),
        (&["#D, #D:d:f:int", "d:f:1", "d:e:1"], None),
        (&["a:*1|int", "b:2", "c:3"], Some(r#"{"a":1,"b":2,"c":3}"#)),
    ] {
        let mut ctx = Context::new();
        let values = sources
            .iter()
            .map(|s| ctx.compile_str("in.cue", s))
            .collect::<Result<Vec<_>, _>>()?;
        let batch = ctx.unify(&values);
        let chain = values[1..]
            .iter()
            .fold(values[0], |a, &b| ctx.unify_at(a, b));
        for v in [batch, chain] {
            assert_eq!(ctx.validate(v, true).is_ok(), json.is_some(), "{sources:?}");
            if let Some(expected) = json {
                assert_eq!(ctx.export_json(v)?, expected, "{sources:?}");
            }
        }
    }
    Ok(())
}

#[test]
fn unify_accept_places_field_errors_at_the_schema() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a:{x:1}, b:{y:2}, c:close({x:int}), d:c, e:{x:3}")?;
    let [left, right, schema, alias, other] =
        ["a", "b", "c", "d", "e"].map(|p| ctx.lookup(root, p).expect("field"));
    let rejected = ctx.unify_accept(left, right, schema);
    assert_eq!(ctx.path_string(rejected), "c");
    let err = ctx.value_err(rejected).expect("field error");
    let diagnostic = &ctx.task_error(&err).diagnostics[0];
    assert_eq!(diagnostic.path, "c");
    assert_eq!(diagnostic.msg, "field not allowed: y");
    let conflict = ctx.unify_accept(left, other, schema);
    assert_eq!(ctx.path_string(conflict), "a");
    assert!(ctx.value_err(conflict).is_some());
    let accepted = ctx.unify_accept(left, right, alias);
    assert_eq!(ctx.export_json(accepted)?, r#"{"x":1,"y":2}"#);
    Ok(())
}
