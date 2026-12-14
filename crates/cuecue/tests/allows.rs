//! Selector cases from Go CUE v0.18.0 `cue/types_test.go`, `TestAllows`.
use cuecue::{
    Context,
    Selector::{AnyIndex, AnyString, Definition, Field, Hidden, Index, Pattern},
};

#[test]
fn allows() -> Result<(), cuecue::Error> {
    for (source, selector, expected) in [
        ("x: {\n\ta: int\n}", Field("b"), true),
        ("x: #Def\n#Def: {\n\ta: int\n}", Field("b"), false),
        ("x: close({\n\ta: int\n})", Field("b"), false),
        ("x: #X\n#X: [>\"a\"]: 1", Field("b"), true),
        ("x: [...int]", Index(100), true),
        ("x: []", Index(0), false),
        ("x: [1]", Index(0), true),
        ("x: [1]", Definition("#foo"), true),
        ("x: #Def\nx: [1]\n#Def: [...int]", Definition("#foo"), true),
        ("x: #Def\nx: [1]\n#Def: [...int]", Field("foo"), false),
        ("x: 1", Definition("#foo"), true),
        ("x: #Def\nx: 1\n#Def: int", Field("foo"), false),
        ("x: [1]", AnyIndex, false),
        ("x: [1,...int] & [1]", AnyIndex, false),
        ("x: [1] & [1,...int]", Index(3), false),
        ("x: [...int] & [2]", Index(0), true),
        ("x: [1] & [...]", AnyIndex, false),
        ("x: [...int] & [...>0]", AnyIndex, true),
        ("x: [...int]", AnyIndex, true),
        ("x: 1", AnyString, false),
        ("x: #Def\nx: 1\n#Def: int", Definition("#foo"), true),
        ("x: _", AnyString, true),
        ("x: _", AnyIndex, true),
        ("x: [...int] | 1", AnyIndex, true),
        ("x: [] | [...int]", AnyIndex, true),
        ("x: [1, 2] | [3, 2]", AnyIndex, false),
        ("x: \"foo\" | 1", AnyIndex, false),
        ("x: {} | 1", AnyString, true),
        ("x: #Def\n#Def: { a: 1 } | { b: 1, ... }", AnyString, true),
        ("x: #Def\n#Def: { a: 1 } | { b: 1 }", AnyString, false),
        ("x: #PC\n#PC: [>\"m\"]: int", Field(""), false),
        ("x: #PC\n#PC: [>\"m\"]: int", Field("z"), true),
        ("x: #PC\n#PC: [>\"m\"]: int", AnyString, false),
        ("x: #PC\n#PC: [>\" \"]: int", AnyString, false),
        ("x: {...} & #Def\n#Def: a: int", Field("b"), false),
        ("x: #Def & {...}\n#Def: a: int", Field("b"), false),
        ("x: #Def & {...}\n#Def: a: int", AnyString, false),
        (
            "x: #Def & close({a: int})\n#Def: {a: int, ...}",
            Field("b"),
            false,
        ),
        ("x: y\ny: #Def & {...}\n#Def: a: int", Field("b"), false),
        (
            "x: z.f\nz: {k: 1, f: y} | {k: 2}\nz: k: 1\ny: #Def & {...}\n#Def: a: int",
            Field("b"),
            false,
        ),
        ("x: #Def\n#Def: {a: int, ...}", Field("b"), true),
        (
            "x: #Def1 & #Def2\n#Def1: {a: int, ...}\n#Def2: {b: int, ...}",
            Field("c"),
            true,
        ),
        ("x: #Def & {...}\n#Def: {a: int, ...}", Field("b"), true),
        ("x: y.a\ny: #Def\n#Def: a: {b: int, ...}", Field("c"), true),
        ("x: close({a?: int})", Field("a"), true),
        ("x: close({[string]: int})", AnyString, true),
        ("x: close({})", Field("#foo"), false),
        ("x: 1", Hidden("_x", "_"), true),
        ("x: 1", Pattern, true),
        ("x: [0]", Index(u32::MAX), false),
        ("x: {a:1}", Index(0), false),
        ("x: {a:1,...}", Index(0), true),
        ("x: {...}", AnyIndex, true),
        ("x: y\ny: {a:1,...}", AnyIndex, true),
        ("x: close({a:1,...})", AnyIndex, true),
        ("x: #D\n#D: {a:1,...}", Index(4), true),
        ("x: close({a:1}) & {...}", AnyIndex, false),
        ("x: #D & {...}\n#D: {[string]:int}", AnyIndex, false),
        ("x: {a:1,...} | {b:2}", AnyIndex, false),
        ("x: [...int]", AnyString, false),
        ("x: 1 & 2", Field("b"), false),
        ("x: _|_", AnyString, false),
        ("x: {a:1} & 2", AnyString, true),
        ("x: close({a:1,a:2})", AnyString, false),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", source)?;
        let x = ctx.lookup_field(root, "x").expect("x");
        assert_eq!(ctx.allows(x, selector), expected, "{source} {selector:?}");
    }
    Ok(())
}
