//! Go CUE v0.18.0 Value.Eval followed by Value.Unify.
use cuecue::{Context, Error};

#[test]
fn eval_preserves_nested_constraints() -> Result<(), Error> {
    for (source, other, normal, evaluated) in [
        ("{x?:int}", r#"{x:"ok"}"#, false, true),
        ("{x!:int}", r#"{x:"ok"}"#, false, true),
        ("{[string]:int}", r#"{x:"ok"}"#, false, true),
        ("close({})", "{x:1}", false, false),
        ("{nested:{x?:int}}", r#"{nested:{x:"ok"}}"#, false, false),
        ("{#X:int}", "{#X:string}", false, false),
        ("[...int]", r#"["ok"]"#, false, true),
        ("*1|2", "2", true, true),
        (">0", "-1", false, false),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", &format!("a:{source}, b:a, c:{other}"))?;
        let b = ctx.lookup(root, "b").expect("field b");
        let c = ctx.lookup(root, "c").expect("field c");
        let data = ctx.eval(b);
        assert!(ctx.reference(data).is_none());
        let (op, args) = ctx.expr(data);
        let (expected, operands) = ctx.eval_expr(b);
        assert_eq!((op, args.len()), (expected, operands.len()), "{source}");
        assert!(ctx.reference(b).is_some());
        for (x, y, expected) in [(data, c, evaluated), (c, data, evaluated), (b, c, normal)] {
            let result = ctx.unify_at(x, y);
            assert_eq!(
                ctx.validate(result, false).is_ok(),
                expected,
                "{source} & {other}"
            );
            let result = ctx.unify(&[x, y]);
            assert_eq!(
                ctx.validate(result, false).is_ok(),
                expected,
                "{source} & {other}"
            );
        }
    }
    Ok(())
}

#[test]
fn raw_subsumption_of_evaluated_values() -> Result<(), Error> {
    let raw = cuecue::SubsumeOptions {
        raw: true,
        ..Default::default()
    };
    for (left, right, expected) in [
        ("{x?:int}", "{}", true),
        ("{#X:int}", "{}", false),
        ("{x!:int}", "{}", true),
        ("close({})", "{}", false),
        ("[...int]", "[...string]", true),
        ("{x:int}", "{x?:int}", false),
        ("{[string]:int}", "{}", true),
        ("{[string]:int}", "{x:1}", true),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", &format!("a:{left}, b:{right}"))?;
        let a = ctx.lookup(root, "a").expect("field a");
        let b = ctx.lookup(root, "b").expect("field b");
        let data = ctx.eval(b);
        assert!(!ctx.subsumes_with(a, b, raw), "{left} vs {right}");
        assert_eq!(
            ctx.subsumes_with(a, data, raw),
            expected,
            "{left} vs {right}"
        );
    }
    Ok(())
}

#[test]
fn evaluated_copies_keep_indexed_members() -> Result<(), Error> {
    for count in [8, 9, 20] {
        let fields = (0..count)
            .map(|i| format!("f{i}:{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let items = (0..count)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let mut ctx = Context::new();
        let root = ctx.compile_str(
            "in.cue",
            &format!("s:{{{fields}}}, alias:s, l:[{items}, ...int]"),
        )?;
        for name in ["s", "alias"] {
            let original = ctx.lookup_field(root, name).expect("struct");
            let data = ctx.eval(original);
            for i in [0, count - 1] {
                let key = format!("f{i}");
                let value = ctx.lookup_field(data, &key).expect("evaluated field");
                assert_eq!(ctx.export_json(value)?, i.to_string());
            }
            assert!(ctx.lookup_field(data, "absent").is_none());
        }
        let list = ctx.lookup_field(root, "l").expect("open list");
        let prefix = ctx.default(list).expect("default list");
        for i in [0, count - 1] {
            let value = ctx
                .lookup_path(prefix, &[cuecue::Selector::Index(i)])
                .expect("list element");
            assert_eq!(ctx.export_json(value)?, i.to_string());
        }
        assert!(
            ctx.lookup_path(prefix, &[cuecue::Selector::Index(count)])
                .is_none()
        );
    }
    Ok(())
}
