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
