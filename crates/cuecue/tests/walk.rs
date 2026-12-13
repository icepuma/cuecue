//! Go CUE v0.18.0 `Value.Walk`, `Value.Kind` and `Value.IsConcrete`.
//! Includes all inputs from `cue/types_test.go` (`TestWalk`).
use cuecue::Context;

const CASES: &[(&str, &str)] = &[
    ("\"\"", ":string/true"),
    ("null", ":null/true"),
    ("_|_", ":_|_/true"),
    ("(a.b)\na: {}", ":_|_/false"),
    ("true", ":bool/true"),
    ("false", ":bool/true"),
    ("bool", ":_|_/false"),
    ("\"str\"", ":string/true"),
    ("12_000", ":int/true"),
    ("12.000", ":float/true"),
    ("12M", ":int/true"),
    ("3.0e100", ":float/true"),
    ("[]", ":list/true"),
    (
        "[1, 2, 3]",
        ":list/true [0]:int/true [1]:int/true [2]:int/true",
    ),
    ("[int]", ":list/true [0]:_|_/false"),
    ("3 * [1, 2]", ":_|_/true"),
    ("[7, 8] + [1, 2]", ":_|_/true"),
    ("{}", ":struct/true"),
    (
        "{a: 2, b: 3, c: [\"A\", \"B\"]}",
        ":struct/true a:int/true b:int/true c:list/true c[0]:string/true c[1]:string/true",
    ),
    (
        "{x:1, #def:2, _h:3, opt?:4, req!:5, y:[1, 2, ...int]}",
        ":struct/true x:int/true y:list/true y[0]:int/true y[1]:int/true",
    ),
    ("{a: 1, b: _|_}", ":_|_/true"),
    (
        "{a: 1, b: missing.x, missing: {}}",
        ":struct/true a:int/true b:_|_/false missing:struct/true",
    ),
    ("1|*2", ":_|_/false"),
    ("*{a:1}|{b:2}", ":_|_/false"),
    ("*[1]|[2]", ":_|_/false"),
    ("int", ":_|_/false"),
    ("len", ":func/true"),
    ("[...int]", ":list/true"),
    ("[1,2,...]", ":list/true [0]:int/true [1]:int/true"),
    (
        "{x: 1, y: x, z: {x: 7}, ref: z}",
        ":struct/true x:int/true y:int/true z:struct/true z.x:int/true ref:struct/true ref.x:int/true",
    ),
    ("[1,_|_]", ":_|_/true"),
    (
        "{a:1,b:a + 2,c:[{x:3}]}",
        ":struct/true a:int/true b:int/true c:list/true c[0]:struct/true c[0].x:int/true",
    ),
    ("{x: int, y:x + 1}", ":struct/true x:_|_/false y:_|_/false"),
    ("{a: 1 & 2}", ":_|_/true"),
    (
        "{a: {x:1}, b: a}",
        ":struct/true a:struct/true a.x:int/true b:struct/true b.x:int/true",
    ),
    ("{a!: int}", ":struct/true"),
    ("{a?:int}", ":struct/true"),
    ("1 & 2", ":_|_/true"),
    (
        "{a: *1|2, b: *{x:3}|{y:4}}",
        ":struct/true a:_|_/false b:_|_/false",
    ),
    (
        "{items: [1,2], other: items}",
        ":struct/true items:list/true items[0]:int/true items[1]:int/true other:list/true items[0]:int/true items[1]:int/true",
    ),
    (
        "{_a:{x:1}, b:_a,c:_a}",
        ":struct/true b:struct/true b.x:int/true c:struct/true c.x:int/true",
    ),
    (
        "{a:1, b:2} & {c: 3, a:1}",
        ":struct/true c:int/true a:int/true b:int/true",
    ),
    (
        "{name:\"a\", (name):[1, 2]}",
        ":struct/true name:string/true a:list/true a[0]:int/true a[1]:int/true",
    ),
    (
        "{a:1,b:a+1,c:a+b}",
        ":struct/true a:int/true b:int/true c:int/true",
    ),
    ("{x: int, b: x>2}", ":struct/true x:_|_/false b:_|_/false"),
    (
        "{a:1, b:2, [\"g\"]: int}",
        ":struct/true a:int/true b:int/true",
    ),
    (
        "{x: [for i in [3,2,1] {i}]}",
        ":struct/true x:list/true x[0]:int/true x[1]:int/true x[2]:int/true",
    ),
    (
        "{a: [1,2] & [...int]}",
        ":struct/true a:list/true a[0]:int/true a[1]:int/true",
    ),
    ("bytes", ":_|_/false"),
    ("string", ":_|_/false"),
    (">=0", ":_|_/false"),
    ("{a:1, a:2}", ":_|_/true"),
    ("1.0", ":float/true"),
    ("{value:*null|string}", ":struct/true value:_|_/false"),
    ("1.5", ":float/true"),
    ("'test'", ":bytes/true"),
    (
        "[\"a\", \"b\", ...string]",
        ":list/true [0]:string/true [1]:string/true",
    ),
    (
        "{a: {z:1, x:2}, b: a & {w: 3}}",
        ":struct/true a:struct/true a.z:int/true a.x:int/true b:struct/true b.w:int/true b.z:int/true b.x:int/true",
    ),
];

#[test]
fn traversal() -> Result<(), cuecue::Error> {
    let mut differences = Vec::new();
    for &(source, expected) in CASES {
        let mut ctx = Context::new();
        let v = ctx.compile_str("in.cue", source)?;
        let mut visits = Vec::new();
        ctx.walk(
            v,
            |ctx, value| {
                visits.push(format!(
                    "{}:{}/{}",
                    ctx.path_string(value),
                    ctx.kind(value).name(),
                    ctx.is_concrete(value)
                ));
                true
            },
            |_, _| {},
        );
        let got = visits.join(" ");
        if got != expected {
            differences.push(format!("{source}: got {got}, want {expected}"));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    Ok(())
}

#[test]
fn prune_containers_but_finish_leaves() -> Result<(), cuecue::Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("in.cue", "a: [1, {x: 2}]\nb: {y:3}\nc: 4")?;
    let events = std::cell::RefCell::new(Vec::new());
    ctx.walk(
        v,
        |ctx, value| {
            let path = ctx.path_string(value);
            events.borrow_mut().push(format!("+{path}"));
            path.is_empty() || path == "a"
        },
        |ctx, value| {
            events
                .borrow_mut()
                .push(format!("-{}", ctx.path_string(value)));
        },
    );
    assert_eq!(
        events.into_inner(),
        [
            "+", "+a", "+a[0]", "-a[0]", "+a[1]", "-a", "+b", "+c", "-c", "-"
        ]
    );
    Ok(())
}
