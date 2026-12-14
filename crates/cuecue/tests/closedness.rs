//! Go CUE v0.18.0 reports how a value was closed separately from which fields it allows.
use cuecue::{Context, Error, Selector};

fn check(source: &str, expected: (bool, bool, bool)) -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", source)?;
    let a = ctx.lookup(root, "a").expect("field a");
    let actual = (
        ctx.is_closed(a),
        ctx.is_closed_recursively(a),
        ctx.allows(a, Selector::Field("q")),
    );
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn closedness_and_allowed_fields() -> Result<(), Error> {
    for (source, expected) in [
        ("#D:{x:int}, a:#D", (true, true, false)),
        ("#D:{x:int,...}, a:#D", (true, true, true)),
        ("#D:int, a:#D", (true, true, false)),
        ("#D:1, a:#D", (true, true, false)),
        ("#D:_, a:#D", (true, true, true)),
        ("#D:[int], a:#D", (true, true, false)),
        ("#D:{x:{y:int}}, a:#D.x", (true, true, false)),
        ("#D:{x:{y:int,...}}, a:#D.x", (true, true, true)),
        ("#D:{x:int}, a:{#D}", (true, true, false)),
        ("#D:{x:int}, a:#D & {x:1}", (true, true, false)),
        ("#D:{x:int}, b:#D, a:b", (true, true, false)),
        ("#D:{x:int}, a:#D | {y:int}", (false, false, true)),
        ("a:close({x:int})", (true, false, false)),
        ("a:close({x:int,...})", (true, false, true)),
        ("b:close({x:int}),a:b", (true, false, false)),
        ("b:close({x:{}}),a:b.x", (false, false, true)),
        ("a:{x:int}", (false, false, true)),
        ("a:{...}", (false, false, true)),
        ("a:[1]", (false, false, false)),
        ("a:[...int]", (false, false, false)),
        ("a: 1", (false, false, false)),
        ("a: int", (false, false, false)),
        ("a: close({x:int}) & {x:1}", (true, false, false)),
        ("a: close({x:int}) & {...}", (true, false, false)),
        ("a: {close({x:int})}", (true, false, false)),
        ("#D:{x:int},a: {x:#D}.x", (true, true, false)),
        ("#D:{x:int}, a:[#D][0]", (true, true, false)),
        ("#D:{x:int},a: #D & {...}", (true, true, false)),
        ("#D: {x: {y:int}}, a: {#D}.x", (true, true, false)),
    ] {
        check(source, expected)?;
    }
    Ok(())
}

#[test]
fn embedded_definitions_and_field_selections() -> Result<(), Error> {
    for (definition, open) in [
        ("{x:int}", false),
        ("{x:int,...}", true),
        ("{x:int, [string]:int}", true),
        ("{x:{y:int}}", false),
        ("{x:{y:int},...}", true),
    ] {
        // A conflict between closed definitions leaves an error value.
        // Go permits further fields on that value.
        for (expr, allows) in [
            ("{#D, z:1}", true),
            ("{#D, ...}", open),
            ("{#D, x:_}", open),
            ("{#D, z:1}.x", false),
            ("#D.x", false),
            ("{#D}.x", false),
            ("[#D.x][0]", false),
            ("{v:#D}.v.x", false),
            ("{#D}&{x:_}", open),
            ("{#D, #E}", true),
            ("{v:#D}.v", open),
        ] {
            check(
                &format!("#D:{definition},#E:{{z:int}},a:{expr}"),
                (true, true, allows),
            )?;
        }
    }
    Ok(())
}
