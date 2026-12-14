//! Expected results from Go CUE v0.18.0 Value.Subsume for all option combinations.
use cuecue::{Context, SubsumeOptions};

fn profile(mask: u8) -> SubsumeOptions {
    SubsumeOptions {
        raw: mask & 1 != 0,
        schema: mask & 2 != 0,
        final_data: mask & 4 != 0,
    }
}

fn check(options: SubsumeOptions, prefix: &str, cases: &[(&str, &str, bool)]) {
    for &(left, right, expected) in cases {
        let mut ctx = Context::new();
        let root = ctx
            .compile_str("in.cue", &format!("{prefix}a: {left}\nb: {right}"))
            .expect("compile");
        let a = ctx.lookup(root, "a").expect("left");
        let b = ctx.lookup(root, "b").expect("right");
        assert_eq!(
            ctx.subsumes_with(a, b, options),
            expected,
            "{left} vs {right} {options:?}"
        );
    }
}

#[test]
fn structs() {
    for mask in 0..8 {
        let options = profile(mask);
        let defaults = !options.raw || options.final_data;
        let schema = options.schema;
        let final_data = options.final_data;
        check(
            options,
            "",
            &[
                ("{a:1}", "{a:*1|2}", defaults),
                ("{a:1}", "{a?:*1|2}", false),
                ("close({})", "{}", defaults || schema),
                ("close({})", "{a?:1}", schema || final_data),
                ("close({})", "{a:1}", schema),
                ("close({})", "{#X:int}", defaults || schema),
                ("{#X:int}", "{}", final_data),
                ("{_x:int}", "{}", final_data),
                ("{a?: int}", "{}", final_data),
                ("{a!: int}", "{}", final_data),
                ("{a?: int}", "{a?:string}", false),
                ("{a!:int}", "{a?:int}", false),
                ("{a:1}", "{a!:1}", false),
                ("{a?: int}", "close({})", true),
                ("{[string]:int}", "{a:1}", final_data),
                ("{[string]:int}", "{a:\"x\"}", false),
                ("{[string]:int}", "{[string]:string}", false),
                ("{x:int}|{x:string}", "{x:1}", true),
                ("{x:int}", "{x:1}|{x:2}", false),
                ("{}", "{a:1}|{a:2}", false),
                ("{a:int}", "*{a:1}|{a:\"a\"}", defaults),
                ("{x:int}|{x:string}", "{x:1}|{x:\"a\"}", true),
                ("{a?:int}", "{...}", final_data),
                ("{a?:int}", "{[string]:int}", true),
                ("{a?:int}", "{a:string}", false),
                ("close({a?:int})", "{a:1}", defaults || schema),
                ("{x:1}|{x:2}", "{x:1}|{x:2}", true),
            ],
        );
    }
}

#[test]
fn lists() {
    for mask in 0..8 {
        let options = profile(mask);
        let defaults = !options.raw || options.final_data;

        check(
            options,
            "",
            &[
                ("[...int]", "[\"a\"]", false),
                ("[1,...int]", "[1,\"a\"]", false),
                ("[]", "[1]", false),
                ("[...int]", "[...string]", defaults),
                ("[...int]", "[...1]", true),
                ("[1]", "[1,...int]", defaults),
                ("[1]", "[1,2]", false),
                ("[1,...]", "[]", false),
                ("[1,...int]", "[1,2,3]", true),
                ("[...int]", "[1,...string]", defaults),
                ("[...int]", "[1,...]", defaults),
                ("[...int]", "[*1|\"a\"]", defaults),
                ("[1]", "[*1|2]", defaults),
                ("[1]", "[1]|[1,2]", false),
                ("[...int]", "[1]|[2]", false),
                ("[...int]", "[...int]|[\"a\"]", false),
                ("[1,2]", "*[1,2]|[1]", defaults),
                ("[...int]", "[1,2,...int]", true),
                ("[...int]", "[1,...int] & [1,...>0]", true),
                ("[...int]", "[...]", defaults),
                ("[...int]", "[...int]", true),
                ("[...int]", "[...number]", defaults),
                ("[...number]", "[...int]", true),
                ("[...1]", "[...*1|2]", defaults),
                ("[...int]", "[...string] & []", true),
                ("[]", "[...]", defaults),
            ],
        );
    }
}

#[test]
fn scalars_and_disjunctions() {
    for mask in 0..8 {
        let options = profile(mask);
        let defaults = !options.raw || options.final_data;

        check(
            options,
            "",
            &[
                ("1", "*1|2", defaults),
                ("1", "1|2", false),
                ("*1|2", "2", true),
                ("*1|2", "1|*2", defaults),
                ("*1|2", "1|2", true),
                ("1|2", "*1|2", defaults),
                ("1|2", "2|3", false),
                ("*1|*2|3", "*1|*2|4", defaults),
                ("1", "*1|*2|3", false),
                ("*1|2", "*2|3", defaults),
                ("1|2", "*2|3", defaults),
                ("*1|2", "*1|3", defaults),
                ("!=0", ">0", true),
                ("!=0", ">=0", false),
                ("!=5", "<5", true),
                ("!=5", "<=4", true),
                (">= \"a\"", ">\"b\"", true),
                (">= 'a'", ">'b'", true),
                ("!=1", "!=2", false),
                ("!=1", "!=1", true),
                (">=1", ">1", true),
                ("int", "*1|\"x\"", defaults),
                ("int", "int|string", false),
                ("int|string", "*1|false", defaults),
                ("1|2", "*1|*2|4", defaults),
                ("*1|2", "*1|*2|4", defaults),
                ("1|2", "*1|*2|3", defaults),
                ("1|*2", "*1|2", defaults),
                ("!=null", "string", false),
                ("!=null", "int", false),
                ("!=null", "{}", false),
                ("!=null", "[1]", false),
                ("!=null", ">=0", false),
                (">=0", "int & >0", true),
                (">0", ">=1 & int", true),
                (">=1", "int & <2", false),
            ],
        );
    }
}

#[test]
fn open_lists() {
    for mask in 0..8 {
        let options = profile(mask);
        let defaults = !options.raw || options.final_data;

        let final_data = options.final_data;
        check(
            options,
            "@experiment(openlists)\n",
            &[
                ("[...string]", "[]", final_data),
                ("[]", "[1]", true),
                ("[]", "[...int]", true),
                ("[...string]", "[...int]", defaults),
                ("[1]", "[1,2]", true),
                ("[]", "[...string]", true),
                ("[1,...int]", "[1]", final_data),
            ],
        );
    }
}

#[test]
fn recursive_list_tails() {
    for (left, right, expected) in [
        ("[...#A]", "[...#B]", true),
        ("[...#A]", "[...#B | int]", false),
        ("[...{x:#A}]", "[...{x:#B}]", true),
        ("[...{x:#A}]", "[...{x:#B} | int]", false),
        ("*[...{x:#A}] | int", "*[...{x:#B}] | int", true),
    ] {
        let mut ctx = Context::new();
        let root = ctx
            .compile_str("in.cue", &format!("a:#A, b:#B, #A:{left}, #B:{right}"))
            .expect("compile");
        let a = ctx.lookup(root, "a").expect("left");
        let b = ctx.lookup(root, "b").expect("right");
        assert!(ctx.subsumes(a, b));
        let raw = SubsumeOptions {
            raw: true,
            ..Default::default()
        };
        assert_eq!(ctx.subsumes_with(a, b, raw), expected, "{left} vs {right}");
    }
}

const DIAGNOSTICS: &[(&str, &str, &str, &str)] = &[
    ("1", "2", "value not an instance", "value not an instance"),
    (
        "a:int",
        "a:\"x\"",
        "field a not present in {a:\"x\"} (and 1 more errors)",
        "field a not present in {a:\"x\"}:\n    b.cue:1:1\nmissing field \"a\"",
    ),
    (
        "a:{b:1}",
        "a:{b:2}",
        "field b not present in {b:2} (and 2 more errors)",
        "field a not present in {a:{b:2}}:\n    b.cue:1:1\nfield b not present in {b:2}:\n    b.cue:1:3\nmissing field \"a\"",
    ),
    (
        "a:{b:1}",
        "a:{}",
        "regular field is constraint in subsumed value: b (and 2 more errors)",
        "field a not present in {a:{}}:\n    b.cue:1:1\nmissing field \"a\"\nregular field is constraint in subsumed value: b",
    ),
    (
        "a:int",
        "{}",
        "regular field is constraint in subsumed value: a (and 1 more errors)",
        "regular field is constraint in subsumed value: a\nvalue not an instance",
    ),
    (
        "a!:int",
        "a?:int",
        "field a not present in {a?:int} (and 1 more errors)",
        "field a not present in {a?:int}:\n    b.cue:1:1\nmissing field \"a\"",
    ),
    (
        "[]",
        "_",
        "list does not subsume _ (type _) (and 1 more errors)",
        "list does not subsume _ (type _):\n    b.cue:1:1\nvalue not an instance",
    ),
    (
        "close({})",
        "{b:1}",
        "field not allowed in closed struct: b (and 1 more errors)",
        "field not allowed in closed struct: b\nvalue not an instance",
    ),
    (
        "a:string",
        "{a:1,b:[2,3],c:{x:1}}",
        "field a not present in {a:1,b:[2,3],c:{x:1}} (and 1 more errors)",
        "field a not present in {a:1,b:[2,3],c:{x:1}}:\n    b.cue:1:1\nmissing field \"a\"",
    ),
    (
        "\"x y\":1",
        "\"x y\":2",
        "field \"x y\" not present in {\"x y\":2} (and 1 more errors)",
        "field \"x y\" not present in {\"x y\":2}:\n    b.cue:1:1\nmissing field \"\\\"x y\\\"\"",
    ),
    (
        "[int]",
        "{}",
        "list does not subsume {} (type struct) (and 1 more errors)",
        "list does not subsume {} (type struct):\n    b.cue:1:1\nvalue not an instance",
    ),
    (
        "{a:[int]}",
        "{a:1}",
        "list does not subsume 1 (type int) (and 2 more errors)",
        "field a not present in {a:1}:\n    b.cue:1:1\nlist does not subsume 1 (type int):\n    b.cue:1:4\nmissing field \"a\"",
    ),
    (
        "{a:1}|{b:2}",
        "{b:3}",
        "regular field is constraint in subsumed value: a (and 2 more errors)",
        "field b not present in {b:3}:\n    b.cue:1:1\nmissing field \"b\"\nregular field is constraint in subsumed value: a",
    ),
    (
        "[string]:int",
        "[=~\"x\"]:string",
        "value not an instance: inexact subsumption",
        "value not an instance: inexact subsumption",
    ),
    (
        "a:int&string",
        "a:4",
        "value not an instance",
        "value not an instance",
    ),
    (
        "x:[string]:int",
        "x:[=~\"x\"]:string",
        "field x not present in {x:{}} (and 1 more errors): inexact subsumption",
        "field x not present in {x:{}}:\n    b.cue:1:1\nmissing field \"x\"",
    ),
    (
        "[int]",
        "int|string",
        "list does not subsume int | string (type (int|string)) (and 1 more errors)",
        "list does not subsume int | string (type (int|string)):\n    b.cue:1:1\nvalue not an instance",
    ),
];

#[test]
fn diagnostic_order_and_source_positions() -> Result<(), cuecue::Error> {
    for &(left, right, summary, details) in DIAGNOSTICS {
        let mut ctx = Context::new();
        let a = ctx.compile_str_with("a.cue", left, cuecue::CompileOptions::default())?;
        let b = ctx.compile_str_with("b.cue", right, cuecue::CompileOptions::default())?;
        let mut err = ctx.subsume(a, b).expect_err("not subsumed");
        assert_eq!(err.summary(), summary, "{left} vs {right}");
        assert_eq!(err.inexact, summary.ends_with(": inexact subsumption"));
        err.error.sanitize(std::path::Path::new(""));
        assert_eq!(err.to_string(), details, "{left} vs {right}");
    }
    Ok(())
}

#[test]
fn child_conflicts_make_the_whole_operand_bottom() -> Result<(), cuecue::Error> {
    for mask in 0..8 {
        for (left, right, expected) in [
            ("a:1", "b:1&2", true),
            ("a:1&2", "a:1&2", true),
            ("a:1&2", "{}", false),
            ("a:1", "a:3,b:1&2", true),
            ("[int]", "[1&2]", true),
            ("a?:1&2", "a:2", false),
            ("a:[1&2]", "a:[2]", false),
        ] {
            let mut ctx = Context::new();
            let a = ctx.compile_str("a.cue", left)?;
            let b = ctx.compile_str("b.cue", right)?;
            assert_eq!(
                ctx.subsumes_with(a, b, profile(mask)),
                expected,
                "{left} vs {right}"
            );
            assert_eq!(
                ctx.subsume_with(a, b, profile(mask)).is_ok(),
                expected,
                "{left} vs {right}"
            );
        }
    }
    Ok(())
}

fn check_functions(src: &str, expected: bool) {
    let mut ctx = Context::new();
    let root = ctx
        .compile_str("in.cue", &format!("@experiment(functions)\n{src}"))
        .expect("function declarations");
    let a = ctx.lookup(root, "a").expect("left");
    let b = ctx.lookup(root, "b").expect("right");
    for mask in 0..8 {
        let options = profile(mask);
        assert_eq!(
            ctx.subsumes_with(a, b, options),
            expected,
            "{src} {options:?}"
        );
        let result = ctx.subsume_with(a, b, options);
        assert_eq!(result.is_ok(), expected, "{src} {options:?}");
        if let Err(err) = result {
            assert_eq!(
                err.to_string(),
                "value not an instance",
                "{src} {options:?}"
            );
        }
    }
}

#[test]
fn function_parameter_contracts() {
    // Each row is the left signature. A '1' marks a right signature
    // subsumed by this row, in the same order as the rows.
    let signatures = [
        ("int", "11............1"),
        ("a: int", ".1............."),
        ("a: number", ".111..........."),
        ("a: <10", "...1..........."),
        ("n: int, ...", "....1.........."),
        ("n?: int, ...", "111111111111111"),
        ("n!: int, ...", "....1.1........"),
        ("int, int", ".......1......."),
        ("x: _, ...", "........1......"),
        ("a: int, m?: int, ...", ".1.......1....."),
        ("a?: int, m?: int, ...", "11..11111111111"),
        ("...", "111111111111111"),
        ("", "............1.."),
        ("int, a!: int", ".............1."),
        ("int, a?: int", "11...........11"),
    ];
    for (left, row) in signatures {
        assert_eq!(row.len(), signatures.len());
        for ((right, _), result) in signatures.iter().zip(row.bytes()) {
            check_functions(
                &format!("a: func({left}) -> int, b: func({right}) -> int"),
                result == b'1',
            );
        }
    }
}

#[test]
fn function_values_results_and_builtins() {
    for (src, expected) in [
        ("a:func(n:int)->number,b:func(n:int)->int", true),
        ("a:func(n:int)->int,b:func(n:int)->number", false),
        ("f:func(n:int)->int:n+1,a:f,b:f", true),
        ("a:func(n:int)->int:n+1,b:func(n:int)->int:n+1", false),
        ("a:func(n: int)->int,b:func(n:int)->int:n+1", true),
        ("f:func(a:int,b:int)->int:a*b,g:f(2,...),a:g,b:g", true),
        ("f:func(a:int,b:int)->int:a*b,a:f(2,...),b:f(2,...)", false),
        ("f:func(a:int,b:int)->int:a*b,a:f(2,...),b:f(3,...)", false),
        (
            "f:func(n:int)->int:n, T:func(n:<8,...)->int,a:f,b:T&f",
            true,
        ),
        (
            "f:func(n:int)->int:n, T:func(n:<8,...)->int,a:T&f,b:f",
            false,
        ),
        (
            "xs:[for k in [3,4]{func(x:int)->int:x*k}],a:xs[0],b:xs[1]",
            false,
        ),
        ("a:func(x:int)->int,b:42", false),
        ("a:_,b:func(x:int)->int:x", true),
        (
            "import \"strings\"\na:strings.ToLower,b:strings.ToUpper",
            false,
        ),
        (
            "import \"strings\"\na:func(string)->string,b:strings.ToLower",
            true,
        ),
        (
            "import \"strings\"\na:func(arg:string)->string,b:strings.ToLower",
            false,
        ),
        (
            "import \"strings\"\na:func(string)->int,b:strings.ToLower",
            false,
        ),
        (
            "import \"strings\"\na:strings.ToLower,b:func(string)->string",
            false,
        ),
        (
            "import \"strings\"\na:func(string)->string,b:strings.ToLower & func(string)->string",
            true,
        ),
    ] {
        check_functions(src, expected);
    }
}

#[test]
fn deep_comparisons_reach_the_leaf_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let mut ctx = Context::new();
            let nested = |leaf| format!("{}{}{}", "{a:".repeat(2000), leaf, "}".repeat(2000));
            let a = ctx.compile_str("a.cue", &nested(1)).expect("left");
            let b = ctx.compile_str("b.cue", &nested(1)).expect("equal");
            let c = ctx.compile_str("c.cue", &nested(2)).expect("different");
            assert!(ctx.equals(a, b));
            assert!(ctx.subsumes(a, b));
            assert!(!ctx.equals(a, c));
            assert!(!ctx.subsumes(a, c));
        })
        .expect("comparison thread")
        .join()
        .expect("comparison");
}

#[test]
fn equality_compares_only_the_selected_alternatives() -> Result<(), cuecue::Error> {
    let mut ctx = Context::new();
    for (right, expected) in [
        ("1 | 2", true),
        ("*1 | *2 | bool", true),
        ("*1 | *2 | float", true),
        ("1 | 2 | string", false),
        ("2 | 1", false),
        ("1", false),
    ] {
        let root = ctx.compile_str("eq.cue", &format!("a: *1 | *2 | string\nb: {right}"))?;
        let a = ctx.lookup(root, "a").expect("left");
        let b = ctx.lookup(root, "b").expect("right");
        assert_eq!(ctx.equals(a, b), expected, "{right}");
        assert_eq!(ctx.equals(b, a), expected, "{right}");
        let d = ctx.default(a).expect("tie");
        assert_eq!(ctx.equals(d, b), expected, "{right}");
    }
    Ok(())
}

#[test]
fn subsumption_runs_validators_on_the_right_operand() {
    for raw in [false, true] {
        let options = SubsumeOptions {
            raw,
            ..Default::default()
        };
        check(
            options,
            "import \"strings\"\n",
            &[
                ("strings.MinRunes(1)", "strings.MinRunes(1)", false),
                ("strings.MinRunes(1)", "strings.MinRunes(2)", false),
                ("strings.MinRunes(1)", "string", false),
                ("strings.MinRunes(1)", "\"s\"", true),
                ("strings.MinRunes(1)", "\"\"", false),
            ],
        );
        check(
            options,
            "import \"list\"\n",
            &[
                ("[...int]", "list.MinItems(1)", false),
                ("[...]", "list.UniqueItems", false),
                ("list.MinItems(1)", "list.MinItems(1)", false),
                ("list.MinItems(1)", "[int]", true),
                ("list.MinItems(1)", "[1]", true),
                ("list.MinItems(1)", "[]", false),
                ("list.MinItems(1)", "[1,2,...]", true),
                ("list.MinItems(1)", "[1,2] | [3]", true),
                ("list.MatchN(1, int)", "list.MatchN(1, string)", false),
                ("list.MatchN(1, int)", "list.MatchN(1, int)", false),
                ("list.UniqueItems", "[1, 2]", true),
                ("list.UniqueItems", "[1, 1]", false),
                ("list.UniqueItems", "[int, int]", false),
            ],
        );
        check(
            options,
            "",
            &[
                (">'a'", "'b'", false),
                (">'a'", ">'b'", true),
                ("!=null", "'b'", false),
                ("!=null", "1", true),
                ("matchN(1,[int])", "int", true),
                ("matchN(1,[int])", "1", true),
            ],
        );
    }
}

#[test]
fn validator_equality_and_subsumption_are_distinct() -> Result<(), cuecue::Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "sub.cue",
        "import \"strings\"\na: strings.MinRunes(1)\nb: strings.MinRunes(1)\nc: 1",
    )?;
    let a = ctx.lookup(root, "a").expect("left");
    let b = ctx.lookup(root, "b").expect("right");
    assert!(ctx.equals(a, b));
    assert!(ctx.subsumes(a, a));
    let err = ctx.subsume(a, b).expect_err("incomplete string");
    assert_eq!(
        err.summary(),
        "invalid value strings.MinRunes(1) (does not satisfy strings.MinRunes(1)): non-concrete value string (and 1 more errors)"
    );
    let c = ctx.lookup(root, "c").expect("integer");
    let err = ctx.subsume(a, c).expect_err("wrong argument kind");
    assert_eq!(
        err.summary(),
        "cannot use 1 (type int) as string in argument 1 to strings.MinRunes (and 1 more errors)"
    );
    assert_eq!(err.error.diagnostics[0].positions, ["./sub.cue:4:4"]);
    Ok(())
}

#[test]
fn incomplete_validator_arguments_keep_the_validation_context() -> Result<(), cuecue::Error> {
    let mut ctx = Context::new();
    for (expr, message, columns) in [
        (
            r#"strings.MinRunes(int) & "abc""#,
            r#"invalid value "abc" (does not satisfy strings.MinRunes(int)): non-concrete value int"#,
            vec![4, 21, 28],
        ),
        (
            "strings.MinRunes(string, 1)",
            "error in call to strings.MinRunes: non-concrete value string",
            vec![4, 21],
        ),
        (
            r#"strings.MinRunes(1) & """#,
            r#"invalid value "" (does not satisfy strings.MinRunes(1))"#,
            vec![4, 21, 26],
        ),
    ] {
        let v = ctx.compile_str("arg.cue", &format!("import \"strings\"\na: {expr}"))?;
        let err = ctx.export_json(v).expect_err("invalid");
        let d = &err.diagnostics[0];
        assert_eq!(d.msg, message);
        let expected: Vec<_> = columns.iter().map(|n| format!("./arg.cue:2:{n}")).collect();
        assert_eq!(d.positions, expected);
    }
    Ok(())
}

#[test]
fn validator_equality_observes_the_current_argument_values() -> Result<(), cuecue::Error> {
    // Go v0.18 compares the list shape until a check evaluates its elements.
    // The two arguments can be at different stages after subsumption.
    for (lhs, rhs, before, after) in [
        (
            "list.MatchN(1,{a:{x:1}})",
            "list.MatchN(1,{a:{y:1}})",
            true,
            false,
        ),
        (
            "list.MatchN(1,{a:1})",
            "list.MatchN(1,{a!:1})",
            false,
            false,
        ),
        ("list.MatchN(1,{a?:1})", "list.MatchN(1,{b?:1})", true, true),
        (
            "list.MatchN(1,{a:1})",
            "list.MatchN(1,{a:1,b?:2})",
            true,
            false,
        ),
        ("list.MatchN(1,[1])", "list.MatchN(1,{a:1})", false, false),
        ("matchN(1,[int])", "matchN(1,[int])", true, false),
        ("matchN(1,[int])", "matchN(1,[string])", true, false),
        ("matchN(1,[1])", "matchN(1,[1])", true, true),
        ("matchN(1,[1])", "matchN(1,[2])", true, false),
        ("matchN(1,[int])", "matchN(1,[int,int])", false, false),
        ("matchN(1,[int])", "matchN(2,[int])", false, false),
        ("matchN(1,[int])", "matchN(1,L)", false, true),
        ("matchN(1,L)", "matchN(1,M)", false, false),
        (
            "matchIf(int,{a:1},string)",
            "matchIf(int,{a:2},string)",
            true,
            true,
        ),
        (
            "matchIf(int,{a:1},string)",
            "matchIf(int,{b:1},string)",
            false,
            false,
        ),
        ("list.MatchN(1,int)", "list.MatchN(1,int)", true, true),
        ("list.MatchN(1,int)", "list.MatchN(1,X)", false, false),
        ("list.MatchN(1,int)", "list.MatchN(1,string)", false, false),
        (
            "list.MatchN(1,[int])",
            "list.MatchN(1,[string])",
            true,
            false,
        ),
        ("list.MatchN(1,{a:1})", "list.MatchN(1,{a:2})", true, false),
        ("list.MatchN(1,{a:1})", "list.MatchN(1,{b:1})", false, false),
    ] {
        let mut ctx = Context::new();
        let root = ctx.compile_str(
            "eq.cue",
            &format!(
                "import \"list\"\n_l: list.MinItems(1)\nX:int\nL:[int]\nM:[string]\na: {lhs}\nb: {rhs}"
            ),
        )?;
        let a = ctx.lookup(root, "a").expect("left");
        let b = ctx.lookup(root, "b").expect("right");
        assert_eq!(ctx.equals(a, b), before, "before {lhs} vs {rhs}");
        assert_eq!(ctx.equals(b, a), before, "before {rhs} vs {lhs}");
        let _ = ctx.subsumes(a, b);
        assert_eq!(ctx.equals(a, b), after, "after {lhs} vs {rhs}");
        assert_eq!(ctx.equals(b, a), after, "after {rhs} vs {lhs}");
    }
    Ok(())
}

#[test]
fn unique_items_compares_nested_indices_and_ignores_definitions() -> Result<(), cuecue::Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str(
        "unique.cue",
        r#"import "list"
a: list.UniqueItems([[1], [2]])
b: list.UniqueItems([[1], [1]])
c: list.UniqueItems([{x: [1]}, {x: [2]}])
d: list.UniqueItems([{x: [1], #D: 1}, {x: [1], #D: 2}])
e: list.UniqueItems([[], [1]])"#,
    )?;
    assert_eq!(
        ctx.export_json(root)?,
        r#"{"a":true,"b":false,"c":true,"d":false,"e":true}"#
    );
    Ok(())
}
