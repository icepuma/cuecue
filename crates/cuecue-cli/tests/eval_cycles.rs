//! Compare how eval prints errors and incomplete values.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;

#[test]
fn eval_prints_the_cycle_of_the_selected_alternative() -> io::Result<()> {
    for source in [
        "a: *(and([1]) == _|_) | 1",
        "a:b: *(close(_) == _|_) | 1",
        "a: [*(and([1]) == _|_) | 1]",
        "_x: *(and([1]) == _|_) | 1\na: _x",
        "a: (and([1]) == _|_) | 1",
        "a: (and([1]) == _|_)",
        "a: a + 1",
        "a: {b: b + 1}",
        "x: int, a: x + 1",
    ] {
        for args in [
            &["eval", "-"][..],
            &["eval", "-c", "-"],
            &["eval", "-i", "-"],
            &["eval", "-i", "-c", "-"],
            &["eval", "-c", "-e", "a", "-"],
            &["eval", "-e", "a", "-"],
            &["eval", "-i", "-e", "a", "-"],
        ] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn eval_simplifies_top_in_binary_conjunctions_only() -> io::Result<()> {
    for source in [
        "a: (*(and([1]) == _|_) | 1) & _",
        "x: int, a: _ & (x + 1)",
        "x: int, a: _, a: x + 1",
    ] {
        compare(source, &["eval", "-i", "-"])?;
        compare(source, &["eval", "-i", "-e", "a", "-"])?;
    }
    Ok(())
}

#[test]
fn eval_keeps_default_expression_comments_outside_parentheses() -> io::Result<()> {
    for source in [
        "*(and([1]) == _|_) | 1",
        "a: *(and([1]) == _|_) | _|_",
        "a: [*(close(_) == _|_) | _|_]",
    ] {
        compare(source, &["eval", "-"])?;
        compare(source, &["eval", "-i", "-"])?;
    }
    Ok(())
}

#[test]
fn eval_distinguishes_concrete_checks_from_existing_errors() -> io::Result<()> {
    for source in [
        "_x: *int | 1\na: _x",
        "_x: *{b:int}|{b:1}\na:_x",
        "_x: *[int]|[1]\na:_x",
        "_x: {x:int, b:x+1}\na: _x",
        "_x:{b!:int}\na:_x",
        "a:{b!:{c:int}}",
        "a: [{b!:1}]",
        "a: {b!:1&2}",
        "a:1|2",
        "a: 1&2",
        "a: {hidden?: 1, _other: 2, visible: 3}",
    ] {
        for args in [
            &["eval", "-i", "-c", "-"][..],
            &["eval", "-i", "-c", "-e", "a", "-"],
            &["eval", "-i", "-c", "-a", "-"],
        ] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn eval_preserves_source_order_for_unevaluated_bounds() -> io::Result<()> {
    for source in [
        "x: int, a: x+1 & >0",
        "x: int, a: >0 & x+1",
        "x: int, a: x+1, a: <=5",
        "x: int, a: int & x+1, a: <=5",
        "x: int, a: x+1 & !=x",
        "x: int, a: x+1 & <=5 & int8",
    ] {
        compare(source, &["eval", "-i", "-"])?;
        compare(source, &["eval", "-i", "-e", "a", "-"])?;
    }
    Ok(())
}

#[test]
fn eval_prints_self_references_in_selected_values() -> io::Result<()> {
    for source in [
        "a:a",
        "a:b, b:a",
        "a: a & _",
        "a: a | _",
        "a: [a[0]+1]",
        "a: [a[0]+1, a[1]+1]",
        "b: 1, a: [a[0]+1,a[1]+1,a[2]+1]",
        "foo:1, bar:2, a:[a[0]+1,a[1]+1,a[2]+1,a[3]+1]",
        "a: [a[1]+1, a[0]+1]",
        "a: {x:int,y:x+1}",
    ] {
        compare(source, &["eval", "-e", "a", "-"])?;
        compare(source, &["eval", "-i", "-e", "a", "-"])?;
    }
    Ok(())
}

fn compare(source: &str, args: &[&str]) -> io::Result<()> {
    let go = stdin::run_with_experiment("cue", args, source, "")?;
    let rust = stdin::run_with_experiment(env!("CARGO_BIN_EXE_cuecue"), args, source, "")?;
    assert!(
        matches!(go.status.code(), Some(0 | 1)),
        "{source} {args:?} {go:?}"
    );
    assert_eq!(rust, go, "{source} {args:?}");
    Ok(())
}

#[test]
fn definitions_preserve_the_first_literal_and_evaluate_signs() -> io::Result<()> {
    for number in [
        "0xFF",
        "0b110",
        "0o35",
        "1.5Ki",
        "3K",
        "1_000.0",
        "1e-5",
        "1e30",
        "0.00000000000000000000100",
    ] {
        compare(
            &format!("a: {number}\nb: -{number}\nc: -({number})\nd: +{number}\n"),
            &["def", "-"],
        )?;
    }
    for expr in [
        "255 & 0xFF",
        "0xFF & 255",
        "(-255) & -0xFF",
        "-0xFF & int",
        "[-0xFF, 0xFF]",
        "*-0xFF | int",
    ] {
        compare(&format!("a: {expr}\n"), &["def", "-"])?;
    }
    Ok(())
}

#[test]
fn unary_operators_resolve_choices_before_checking_kind() -> io::Result<()> {
    for op in ["-", "+", "!", ">", "!="] {
        for choice in [
            "1|2",
            "*1|*2|3",
            "*1|2",
            "int|bool",
            "true|false",
            r#""a"|"b""#,
            "null|{}",
            "int|float",
            "[1]|[2]",
        ] {
            for source in [
                format!("x: {op}({choice})\n"),
                format!("a: {choice}\nx: {op}a\n"),
            ] {
                for args in [&["export", "-"][..], &["eval", "-c", "-"], &["def", "-"]] {
                    compare(&source, args)?;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn numeric_expressions_match_go_across_commands() -> io::Result<()> {
    let numbers = [
        "0",
        "-0",
        "0.0",
        "-0.0",
        "1",
        "1.00",
        "10.05",
        "1e-5",
        "1e+20",
        "1e30",
        "1.02e-20",
        "0xFF",
        "0b110",
        "0o35",
        "1.5Ki",
        "3K",
        "1_000.0",
        "123456789012345678901234567890123456",
        "0.00000000000000000000100",
        "0.5",
        "9.99",
        "3.14159",
        "0.1",
        "1e-10",
        "2e-6",
        "-0.01",
        "12Mi",
        "3.0e+5",
        "0XAf",
        "10_000",
        "0o17",
        "-1K",
        "1.2e100",
        "1e-30",
        "1.2e-12",
    ];
    let ops = ["+", "-", "*", "/", "==", "!=", "<", ">=", "&", "|"];
    let commands = ["export", "eval", "def"];
    // Keep the sequence reproducible across platforms and Rust versions.
    let mut seed = 824_113_u32;
    let mut index = |len: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % len
    };
    for _ in 0..1_600 {
        let a = numbers[index(numbers.len())];
        let b = numbers[index(numbers.len())];
        let op = ops[index(ops.len())];
        let x = format!("({a}) {op} ({b})");
        let expr = match index(8) {
            2 => format!("-({x})"),
            3 => format!("[ {x}, {a} ]"),
            4 => format!("*({x}) | {a}"),
            5 => format!("({x}) & number"),
            6 => format!("({x}) & int"),
            7 => format!("({x}) & float"),
            _ => x,
        };
        let command = commands[index(commands.len())];
        compare(&format!("x: {expr}\n"), &[command, "-"])?;
    }
    Ok(())
}

#[test]
fn binary_operators_check_each_operand_and_its_selected_source() -> io::Result<()> {
    for source in [
        r#"x: "a" - "a""#,
        "x: true - false",
        "x: [] - {}",
        "x: null - 3",
        "x: 4 - 'xyz'",
        "a: *false | 1, x: a - 1",
        "x: (*false | 1) - 1",
        "x: (*1 | 2) >= {}",
        "x: false + (*1 | 2)",
        "x: 3 / (*1 | 2) & int",
        "x: 3 - (-1 | 2) & int",
        "x: 3 - (2 - (1 | 2))",
    ] {
        for command in ["def", "eval", "export"] {
            compare(source, &[command, "-"])?;
        }
    }
    Ok(())
}

#[test]
fn matches_check_the_text_and_pattern_independently() -> io::Result<()> {
    for text in ["1", "null", r#""a""#, "'a'", "(*1|2)"] {
        for pattern in ["false", r#""a""#, "'a'", "'['", "(*1|2)"] {
            for op in ["=~", "!~"] {
                compare(&format!("x: {text} {op} {pattern}"), &["eval", "-"])?;
            }
        }
    }
    Ok(())
}

#[test]
fn patterns_use_go_syntax_in_operators_bounds_and_fields() -> io::Result<()> {
    for pattern in [
        r#""\\w""#,
        r#""\\d""#,
        r#""\\s""#,
        r#""\\bπ\\b""#,
        r#""\\141""#,
        r#""\\Q(a)+\\E""#,
        r#""a{1001}""#,
        r#""[a&&b]""#,
        r#""(?=a)""#,
        r#""[z-a]""#,
        r#""[""#,
        r#""a**""#,
        r#""a{""#,
        r#""(?x)abc""#,
    ] {
        for op in ["=~", "!~"] {
            for text in [r#""a""#, r#""π""#, r#""١""#, r#""\u2000""#, r#""(a)+""#] {
                for expr in [
                    format!("{text} {op} {pattern}"),
                    format!("{text} & {op}{pattern}"),
                ] {
                    compare(&format!("x: {expr}"), &["export", "-"])?;
                }
            }
            compare(
                &format!("x: {{[{op}{pattern}]: int, a: 1}}"),
                &["export", "-"],
            )?;
        }
    }
    Ok(())
}

#[test]
fn pattern_bounds_preserve_operand_kinds_and_error_sources() -> io::Result<()> {
    for source in [
        "x: 'a' & =~'a'",
        "x: !~'[' & 'a'",
        "x: \"a\" & =~'a'",
        "x: 1 & =~  2",
        "x: =~(1+1) & 1",
        "a: 2, x: =~a & 1",
        "a: =~2, x: a & 1",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn evaluated_bounds_preserve_types_and_simplify_numeric_ranges() -> io::Result<()> {
    for source in [
        "#D: !=null\nv: !=false & #D",
        "#D: !~\"a\"\nv: >=\"y\" & #D",
        "v: <=2 & >=2",
        "v: <=2 & int & >0",
        "v: <2.0 & float & >=1",
        "v: >=0 & int & <10 & !=3",
        "v: >='a' & <='a'",
        "v: =~'x' & bytes",
        "v: !=null & string",
        "v: !=1 & int",
        "v: !=1.0 & float",
        "v: !=1 & !=1.0",
        "v: !=1.0 & !=1",
    ] {
        for cmd in ["eval", "def", "export"] {
            compare(source, &[cmd, "-"])?;
        }
    }
    Ok(())
}

#[test]
fn comprehension_bindings_link_sources_in_their_own_scope() -> io::Result<()> {
    for source in [
        "a: string | [2,3]\nb: a\nout: [for x in [b] if x {1}]",
        "a: _\nb: a\nout: [for i,x in b {x}]",
        "a: _\nb: a\nout: [for i in [1] for x in b {x}]",
        "a: _\nb: a\nout: {for x in [b] {v:x}}",
        "a: _\nb: a\nout: [for b in [b] {b}]",
        "a: _\nb: a\nout: [for x in [1] let k = b {k}]",
        "@experiment(try)\na: _\nb: a\ntry k = b {out:k}",
        // The condition and the body can still require an alias.
        "a: _\nb: a\nout: [for x in [b] if b {x}]",
        "a: _\nb: a\nout: [for x in [1] {b}]",
    ] {
        compare(source, &["def", "-"])?;
        compare(source, &["eval", "-"])?;
    }
    Ok(())
}

#[test]
fn nested_operators_keep_the_source_of_the_selected_operand() -> io::Result<()> {
    for source in [
        "a:1\nx: [if !a {true}]",
        "a:1\nx: [for i in !a {i}]",
        "a:1\nx: 2 + !a",
        "a:1\nx: !(!a)",
        "a:1\nx: len(+a)",
        "x: +int8",
        "x: len(+(uint32))",
        "x: -int",
        "x: +(<2)",
        "a:1\nx: true + +a",
        "a:+1\nx: [if +a {true}]",
        "a:-1\nx: len(++a)",
        "x: len(+(int & 1))",
        "x: true + +(*1|2)",
        "x: [if +(+1) {1}]",
        "a: true\nx: [a][0][:]",
        "a: string\nx: [1,2][{v:a}.v:]",
        "a: *int | null\nx: [1,2][:[a][0]]",
        "a: int\nx: [a][0] == true",
        "a: _\nx: {v:a}.v + 1",
        "a: *int | null\nx: a == true",
        "a: null | *bool\nx: [if a == true {42}]",
        "a: *(!=1)|1\nx: a + 1",
        "a: *(int & >1)|null\nx: a < 0",
        "a: *_ | [int]\nx: a != null",
        "a: *int8|null\nx: a == true",
        "a: int & >0\nx: a + 1",
        "a: >1 & >1\nx: [if a == true {42}]",
        "a: !=1 & >1\nx: [a][0] + 1",
        "a: _ & int\nx: {v:a}.v + 1",
        "a: (true | >1) & >1\nx: a == true",
    ] {
        for command in ["def", "eval", "export"] {
            compare(source, &[command, "-"])?;
        }
    }
    Ok(())
}

#[test]
fn comprehension_reads_propagate_existing_child_errors_after_sharing() -> io::Result<()> {
    for source in [
        "a: [2,3] & [1,...int]\nout: [if true if [a][0] {1}]",
        "a: [2,3] & [1,...int]\nout: [for i in [1] for x in {b:a}.b {x}]",
        "a: [1,...int] & [2,3]\nout: [for x in [a] if x {1}]",
        "a: [1,...int] & [2,3]\nout: [if ![a][0] {false}]",
        "a: {n: 1&2}\nout: [if {b:a}.b {1}]",
    ] {
        for command in ["def", "eval", "export"] {
            compare(source, &[command, "-"])?;
        }
    }
    // A read before the conflicting field is finalized can still use
    // siblings or report an independent error at the comprehension.
    for source in [
        "out: [if [a][0][1] {1}]\na: [1&2,true]",
        "out: [if {b:a}.b.ok {1}]\na: {fail:1&2,ok:true}",
        "out: [for x in [a] if x.ok {1}]\na: {fail:1&2,ok:true}",
        "out: [for x in {b:a}.b {x}]\na: [2,3] & [1,...int]",
        "out: [if ![a][0] {1}]\na: [2,3] & [1,...int]",
    ] {
        compare(source, &["eval", "-i", "-"])?;
    }
    Ok(())
}

#[test]
fn ordered_bounds_validate_struct_alternatives_after_kind_conflicts() -> io::Result<()> {
    for source in [
        "a: ([int] | {z:1}) & >1\nout: [for i,x in {b:a}.b {i}]",
        "a: >1 & ({z:1} | [int])",
        "a: ({q:2} | {}) & >1",
        "a: ({z:1} | {z:1}) & >1",
        "a: ({z:1} | 1) & >1",
        "a: ({}|false) & >=1 & <=3",
        "a: ({}|false) & >1 & >2",
        "a: ({}|false) & >\"b\"",
        "a: ({}|false) & uint8",
        "a: >1\na: {}|false",
        "x: 1\na: ({}|false) & >x",
        "a: >1 & {z:1}",
        "a: {z:1} & >1",
        "a: ({}|false) & !=1",
        "a: ({z:1}|2) & >1",
    ] {
        for command in ["def", "eval", "export"] {
            compare(source, &[command, "-"])?;
        }
    }
    Ok(())
}

#[test]
fn scalar_reads_of_later_fields_distinguish_shared_structs_and_lists() -> io::Result<()> {
    for source in [
        "out: [if a {1}]\na: [1&2,3]",
        "out: [if a {1}]\na: {n:1&2}",
        "out: [if [a][0] {1}]\na: [2,3] & [1,...int]",
        "out: [for x in [a] if x {1}]\na: [1&2,3]",
        "out: [for x in [a] if x {1}]\na: {n:1&2}",
        "out: ![a][0]\na: {n:1&2}",
        "out: !b\na: {n:1&2}\nb: a",
        "out: !b\na: [1&2,3]\nb: a",
        "out: !a\na: {n:1&2}",
    ] {
        compare(source, &["export", "-"])?;
        compare(source, &["eval", "-i", "-"])?;
    }
    Ok(())
}

#[test]
fn eval_keeps_members_before_a_guard_propagates_a_child_error() -> io::Result<()> {
    for expr in [
        "[if a {1}]",
        "[1, if !a {1}]",
        "[1, if a {1}, 2]",
        "{v:1, if a {q:2}}",
        "[for x in a {x}]",
        "[1, if 1 {1}]",
        "!a",
    ] {
        compare(&format!("a: {{n:1&2}}\nout: {expr}"), &["eval", "-i", "-"])?;
    }
    Ok(())
}

#[test]
fn slice_diagnostics_keep_conversion_range_and_selector_errors() -> io::Result<()> {
    for source in [
        "_n: {}.missing, out: [1,2][:[_n][0]]",
        "_n: {}.missing, out: [1,2][:{x:_n}.x]",
        "_n: {}.missing, out: [1,2][:_n & _]",
        "_n: {}.missing, out: [1,2][:_n]",
        "_n: {}.missing, _i:_n, out: [1,2][:_i]",
        "_n: {}.missing, out: [1,2][:_i], _i:_n",
        "_n: 1&2, out: [1,2][:[_n][0]]",
        "out: [1,2][:[{}.missing][0]]",
        "out: [1,2][1:-1]",
        "out: [1,2][1:0.5]",
        "out: 'ab'[1:1.0]",
        "out: [1,2][-1:1/0]",
        "out: [1,2][1:(1|2)]",
        "out: [1,2][1:{}.missing]",
        "out: [1,2][:_.missing]",
        "out: [1,2][_[0]:]",
        "out: [1,2][:int.n]",
        "n: _, out: [1,2][:(n).missing]",
        "n: {}.missing, i: n, out: [1,2][i:]",
        "n: int, x: n+1, i: x, out: [1,2][:i]",
    ] {
        for args in [
            &["export", "-"][..],
            &["eval", "-i", "-"],
            &["eval", "-i", "-c", "-"],
        ] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn selectors_report_the_source_operand_and_selected_kind() -> io::Result<()> {
    for source in [
        "out: (1+2*3).x",
        "out: (1+1)[0]",
        "out: (1&int).x",
        "out: len([1,2]).x",
        "out: [1,2][0].x",
        "out: 0x11.x",
        "out: (-0xA).x",
        "out: int8.x",
        "out: int8.#x",
        "out: ({x:1}).x.x",
        "out: (1&int).#x",
        "out: (1|1)._x",
        "out: (*1|{}).x",
        "a: *1 | {}, out: a[0]",
        "a: *{} | 1, out: a.x",
        "a: 1 | {}, out: a.x",
        "a: 1, out: a.#x",
        "a: *1 | {}, out: a._x",
        "out: [1,2][:(1+1).x]",
    ] {
        compare(source, &["export", "-"])?;
        compare(source, &["eval", "-i", "-"])?;
    }
    Ok(())
}

#[test]
fn close_uses_the_current_state_of_each_list_alternative() -> io::Result<()> {
    for source in [
        "out: close(or([1,2])) & {z:1}",
        "out: close(or(_l)) & {z:1}\n_l: [1,2]",
        "_l: [1+1,2]\nout: close(or(_l)) & string",
        "_l: [1|2,3]\nout: close(or(_l)) & string",
        r#"out: error("\(close(or([{x:1},{}])))")"#,
        r#"_l: [1,2]
out: error("\(close(close(or(_l))))")"#,
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn diagnostic_reads_distinguish_reserved_fields_and_pending_values() -> io::Result<()> {
    for source in [
        "out: error(\"\\(a)\")\na: {if bool {x:1}}",
        "out: error(\"\\(b)\")\na: {if bool {x:1}}\nb: a",
        "out: [if _a {1}]\n_a: {if true {x:1}}",
        "out: [if _a {1}]\n_a: {if false {x:1}}",
        "out: [if _a {1}]\n_a: {if true {(\"x\"):1}}",
        "out: [for x in _a {x}]\n_a: {if true {1}}",
        "out: [for x in _a {x}]\n_a: {if true {[1]}}",
        "out: error(\"\\(close(close(_a)))\")\n_a: {x:1}|{}",
        "out: error(\"\\(close({if bool {x:1}}))\")",
        "_a: {x:1,if bool {y:2}}\nout: error(\"\\(close(_a))\")",
        "_a: [1,if bool {2}]\nout: error(\"\\(_a & _)\")",
        "_a: {x:1&2}\nout: error(\"\\(_a & _)\")",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn selectors_read_the_list_prefix_before_a_blocked_comprehension_is_final() -> io::Result<()> {
    for source in [
        "out: _b[0]\n_b: [1, for x in _a.v {x}]\n_a: {}",
        "out: _b[1]\n_b: [1, 2, for x in _a.v {x}]\n_a: {v:[3]} | {v:[4]}",
        "out: _b[0]\n_b: [for x in _a.v {x}]\n_a: {}",
        "out: _b[1]\n_b: [1, if _a.v {2}, 3]\n_a: {}",
        "out: *_b[0] | 7\n_b: [1, for x in _a.v {x}]\n_a: {}",
        "@experiment(try)\nout: _b[0]\n_b: [1, for x in _a.v {x} otherwise {7}]\n_a: {}",
        "@experiment(try)\nout: _b[1]\n_b: [1, for x in _a.v {x} otherwise {7}]\n_a: {v:[]}",
        "@experiment(try)\nout: _b[1]\n_b: [1, if _a.v {2} else {7}]\n_a: {v:false}",
        "_b: [1, for x in _a.v {x}]\n_a: {}\nout: _b[0]",
        "out: _b[0]\n_b: [1, for x in _a.v {x}]\n_a: {v: int}",
        "out: _b[1]\n_b: [1, for x in _a.v {x}]\n_a: {v:[2]}",
        "out: len(_b)\n_b: [1, for x in _a.v {x}]\n_a: {}",
    ] {
        for args in [&["export", "-"], &["eval", "-"], &["def", "-"]] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn forward_lookups_use_the_partial_fields_of_a_failed_choice() -> io::Result<()> {
    for source in [
        "out: [for x in _a.v {x}]\n_a: {if _e {v:[1]}} | {v:1&2}\n_e: bool",
        "_a: {if _e {v:[1]}} | {v:1&2}\n_e: bool\nout: [for x in _a.v {x}]",
        "out: [for x in _a {x}]\n_a: {v:1&2} | {v:2&3}",
        "out: _a.v\n_a: {v:1&2} | {v:2&3}",
        "out: _a.v\n_a: ({x:1}|{x:2}) & {v:1,z:{}.missing}",
        "out: _a.v\n_a: ({v:1}|{v:2}) & {}.missing",
        "out: _a[0]\n_a: ({x:1}|{x:2}) & {v:1,z:{}.missing}",
        "out: _a[0]\n_a: {x:{}.missing}|{y:1&2}",
        "out: _a.v\n_a: {}.missing",
        "out: _a.v\n_a: _z.n\n_z: {}",
        "out: _a.v\n_a: {v:1} & _z.n\n_z: {}",
        "out: _a.v\n_a: {v:1} & {}.missing",
        "out: _a[0]\n_a: [1, if {}.missing {2}]",
        "out: _a[0]\n_a: [1, for x in {}.missing {x}]",
        "_a: {}.missing\nout: _a.v",
    ] {
        for args in [&["export", "-"], &["eval", "-"], &["def", "-"]] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn forward_lookups_run_the_producers_of_the_requested_fields() -> io::Result<()> {
    for source in [
        "out: _a.v\n_a: _b\n_b: _c\n_c: {v:[2], if {}.missing {x:1}}",
        "out: _a.p.x\n_a: {p:_c}\n_c: {v:[2], if {}.missing {x:1}}",
        "out: [for x in _a[0].v {x}]\n_a: [_c]\n_c: {v:[2], if {}.missing {x:1}}",
        "out: *_c.v | 9\n_c: {v:[2], if {}.missing {x:1}}",
        "out: _c.v\n_c: {v:1, if {}.missing {(\"x\"):2}}",
        "out: _c.v\n_c: {v:int, if true {{v:2}}}",
        "out: _c.v\n_c: {v:1, if true {v:2}}",
        "out: [for x in _c {x}]\n_c: {v:1, if {}.missing {x:2}}",
        "out: [for x in _c {x}]\n_c: {v:1, if {}.missing {v:2}}",
        "out: [for x in _c {x}]\n_c: {v:int, if true {v:2}}",
        "_c: {v:1, if {}.missing {x:2}}\nout: _c.v",
    ] {
        for args in [&["export", "-"], &["eval", "-"], &["def", "-"]] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn dynamic_labels_use_evaluated_strings_and_keep_direct_references() -> io::Result<()> {
    for source in [
        r#"if bool {("x"): 2}"#,
        r##"if bool {("#x"): 2}"##,
        r#"if bool {("x"+"y"): 2}"#,
        "if bool {(1): 2}",
        "_k: \"s\"\n_a: {(_k): 2}",
        "_z: {y:\"str\"}\nfor x in [1,2] {(_z.y): 2}",
        "_k: \"s\"\nif bool {(\"x\"+_k): 2}",
        "_k: \"s\"\nif {}.foo {(\"x\"+_k): 2}",
        "_k: \"s\"\nbad: 1&2, if bool {(\"x\"+_k): 2}",
    ] {
        for args in [&["eval", "-"], &["def", "-"]] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn mixed_comprehensions_observe_each_requested_arc_in_order() -> io::Result<()> {
    for source in [
        "o: _c.w\np: _c.v\n_c: {v:1, if {}.missing {x:2}, if true {w:3}}",
        "o: _c.v\np: _c.w\n_c: {v:1, if {}.missing {x:2}, if true {w:3}}",
        "o: _c.v\np: _c.v\n_c: {v:1, if {}.missing {x:2}, if true {v:1}}",
        "o: _c.w\np: _c.x\n_c: {v:1, if {}.missing {x:2}, if false {w:3}}",
        "o: _c.w\np: _c.v\n_c: {v:1, if {}.missing {x:2}, if true {(\"w\"):3}}",
        "o: _c.v\np: _c.w\n_c: {v:1, if {}.missing {x:2}, if true {(\"w\"):3}}",
        "o: _c.v\n_c: {v:1, if {}.missing {(\"x\"):2}, if true {w:3}}",
    ] {
        for args in [&["export", "-"], &["eval", "-"], &["def", "-"]] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn a_failed_loop_source_publishes_its_error_before_the_next_selector() -> io::Result<()> {
    for source in [
        "o: [for x in _c {x}]\np: _c.y\n_c: {v:1, if {}.missing {x:2}}",
        "o: [for x in _c {x}]\np: _c.x\n_c: {v:1, if bool {x:2}}",
        "o: [for x in _c {x}]\np: _c[2]\n_c: [1, if {}.missing {2}]",
        "o: [for x in _c {x}]\np: _c[0]\n_c: {v:1} & _z.missing\n_z: {}",
        "o: [for x in _a.p.q {x}]\np: _c.y\n_a: {p:{q:_b}}\n_b: _c\n_c: {v:1, if bool {x:2}}",
        "o: [for x in _c {x}]\np: _a.p.q.y\n_a: {p:{q:_b}}\n_b: _c\n_c: {v:1, if bool {x:2}}",
        "o: _c.v\np: [for x in _c {x}]\n_c: {v:1, if {}.missing {x:2}}",
        "o: [for x in _c {x}]\np: _c.v\n_c: {v:1, if false {x:2}}",
    ] {
        for args in [&["export", "-"], &["eval", "-"], &["def", "-"]] {
            compare(source, args)?;
        }
    }
    Ok(())
}

#[test]
fn reserved_arcs_consume_pending_errors_during_finalization() -> io::Result<()> {
    for source in [
        "p: _c.x\n_c: {v:1, if {}.missing {x: 2, (\"y\"):1}}",
        "p: _c.y\n_c: {v:1, if {}.missing {x: 2, (\"y\"):1}}",
        "p: _c.v\n_c: {v:1, if {}.missing {x: 2, (\"y\"):1}}",
        "p: _c.x + 1\n_c: {v:1, if {}.missing {x: 2, (\"y\"):1}}",
        "p: [for x in _c.x {x}]\n_c: {v:1, if {}.missing {x: 2, (\"y\"):1}}",
        "p: len(_c.x)\n_c: {v:1, if {}.missing {x: 2, (\"y\"):1}}",
        "p: _c.x\n_c: {v:1, x?:1, if {}.missing {(\"y\"):1}}",
        "p: _c.x\n_c: {v:1, x!:1, if {}.missing {(\"y\"):1}}",
        "p: [if _c.x {2}]\n_c: {v:1, x?:1, if {}.missing {(\"y\"):1}}",
        "p: _c.x\n_c: {v:1, if false {x:2}} & {}.missing",
        "p: [for x in _c.x {x}]\n_c: {v:1, if {}.missing {x:2}, if true {(\"y\"):1}}",
        "p: [if _c.x {2}]\n_c: {v:1, if {}.missing {x:2}, if true {(\"y\"):1}}",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn loops_distinguish_reserved_optional_and_required_fields() -> io::Result<()> {
    for source in [
        "p: [for x in _c {x}]\n_c: {v?:1, if true {v:1}}",
        "p: [for x in _c {x}]\n_c: {v?:1, if bool {v:1}}",
        "p: [for x in _c {x}]\n_c: {v!:1, if true {v:1}}",
        "p: [for x in _c {x}]\n_c: {v!:1, if bool {v:1}}",
        "p: [for x in _c {x}]\n_c: {v:1, z?:3, if bool {v:1}}",
        "p: [for x in _c {x}]\n_c: {v:1, z!:3, if bool {v:1}}",
        "p: [for x in _c {x}]\n_c: {v:1, z?:3, if bool {x:1}}",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn repeated_lookups_use_the_completed_state_of_a_reserved_arc() -> io::Result<()> {
    for source in [
        "o: _c.x\np: _c.x\n_c: {v:1, if {}.missing {x: 2}}",
        "o: _c.x\np: [_c.x]\n_c: {v:1, if {}.missing {x: 2, ...}}",
        "o: _c.x\np: _c.x\n_c: {v:1, x?:1, if {}.missing {(\"y\"):1}}",
        "o: _c.x\np: _c.x\n_c: {v:1, x!:1, if {}.missing {(\"y\"):1}}",
        "o: _c.x\np: _c.x\n_c: {v:1, if false {x:2}} & {}.missing",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn resolver_errors_follow_member_evaluation_and_stay_scoped() -> io::Result<()> {
    for source in [
        "p: _c.v\n_c: {v:1, if {}.missing {(\"x\"):2}, if true {v:1}}",
        "p: _c.v\n_c: {v:true, if {}.missing {(\"x\"):2}, if true {v:true}}",
        "p: _c.v\n_c: {v:\"s\", if {}.missing {(\"x\"):2}, if true {v:\"s\"}}",
        "p: _c.v\n_c: {v:1, if {}.missing {(\"x\"):2}, if true {v:3}}",
        "p: _c.v\n_c: {v:[1], if {}.missing {(\"x\"):2}, if true {v:[1]}}",
        "p: _c.v\n_c: {v:1, if false {(\"x\"):2}, if true {v:1}}",
        "p: _c.v\nq: 1 & 1\n_c: {v:1, if {}.missing {(\"x\"):2}}",
        "p: _c.x\nq: _c.v\n_c: {v:1, if {}.missing {x:2}, if true {v:1}}",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn mixed_guard_failures_do_not_start_unrelated_producers() -> io::Result<()> {
    for source in [
        "o: _c.v\n_c: {v:1, if {}.missing {(\"y\"):1}, if {}.missing2 {x:2}}",
        "o: _c.y\n_c: {v:1, if {}.missing {(\"y\"):1}, if {}.missing2 {x:2}}",
        "o: _c.w\n_c: {v:1, if {}.missing {(\"y\"):1}, if {}.missing2 {x:2}}",
        "o: _c.x\n_c: {v:1, if {}.missing {(\"y\"):1}, if {}.missing2 {x:2}}",
        "o: _c.x\n_c: {v:1, if {}.missing {(\"y\"):1}, if true {x:2}}",
        "o: _c.w\n_c: {v:1, if {}.missing {(\"y\"):1}, if true {x:2}}",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn export_reports_file_experiments_labels_tags_and_imports() -> io::Result<()> {
    for source in [
        "a: 1\nx: (a?)\n",
        "@experiment(try)\na: 1\nx: (a?)\n",
        "@experiment(unknown)\nx: 1\n",
        "a: _: b\n",
        "x: 1 @tag(key=foo)\n",
        "x: 1 @tag( key=foo )\n",
        "x: 1 @tag(a b)\n",
        "x: 1 @tag(a\nb=c)\n",
        "package foo\nimport \"mod/esd.tpkg:bar\"\nbar\nz:3\n",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn embedded_scalars_conflict_in_declaration_order() -> io::Result<()> {
    for field in ["y:1", r#"("y"):1"#, "y?:1", "y!:1", "#Y:1"] {
        for body in [format!("3,{field}"), format!("{field},3")] {
            compare(&format!("x: {{{body}}}\n"), &["export", "-"])?;
        }
    }
    Ok(())
}

#[test]
fn partial_disjunctions_report_member_conflicts_before_checking_final_bounds() -> io::Result<()> {
    for source in [
        "a: >10\na:1|2\na:1|2",
        "a: >10\na:1|2\na:3|4",
        "a: (1|2)|(3|4)\na: 5|6",
        "a: {}.z | {}.z\na: 1|2",
        "a: {x?:1}|{x?:3}\na: {x:3}|{x:4}",
        "a: {x:1|2}|{x:3|4}\na: {x:3}|{x:4}",
        "a: {x:{y:3}}|{x:{y:3}}\na: {x:{y:1}}|{x:{y:2}}",
        "#A: {d?: [...#N]}\n#B: {b: string}\n#L: [...#N]\n#N: #A | #B | #L\nt: [string]: (#A | #B) | #L\nt: {x: {d:0}, y: {d:[x]}}",
        "a: 1|2\na: <0\na:2|1",
        "a: (1 & >10) | (2 & >10)\na: 6|7",
        "a: {x: 1 & 2} | {x: 3 & 4}\na: {x: 5} | {x: 6}",
        "a: {x: 1 & 2} | {x: 3 & 4}\na: {x: 1 & 2} | {x: 3 & 4}",
        "a: {x: {b: 1 & 2}} | {x: {b: 3 & 4}}\na: {x: 5} | {x: 6}",
        "a: {x: 1} | {x: 3}\na: {x: 5} | {x: 6}",
        "a: {x: 1 & 2} | {x: 3}\na: {x: 3} | {x: 6}",
        "a: {x?: 1 & 2} | {x?: 3 & 4}\na: {y: 5} | {y: 6}",
        "a: >1\na:1|2\na:1|2",
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}

#[test]
fn export_reports_cycles_at_each_shared_target() -> io::Result<()> {
    for source in [
        "#X:int\nY:{x:#X & Y}",
        "#X:int\nY:{x:Y & #X}",
        "#T:{d?:[...#T]}\nt:[string]:#T\nt:{a:d:[a,b],b:d:[{},{}]}",
        "#T:{d?:[...#T]}\nt:[string]:#T\nt:{a:d:[a],a:d:[b],b:d:[c],c:d:[e],e:{}}",
        "#T:{d?:[...#T]}\nt:[string]:#T\nt:{a:d:[b,{}],a:d:[c,{}],b:d:[a,{}],c:d:[d1,d1],d1:d:[e,{}],e:d:[f,{}],f:{}}",
        "#T:{d?:[...#T]}\nt:[string]:#T\nt:{b:d:[{},{}],a:d:[a,b]}",
        "#T:{d?:[...#T]}\nt:[string]:#T\nt:{a:d:[b,c],a:d:[g,g],b:d:[a],c:d:[a],g:{}}",
        r#"#T: {c?:string,({c:"x"}|{c:_|_}),d?:[...#T]}
t:[string]:#T
t: {a:{c:"x",d:[a]}, b:{c:"x",d:[a]}}"#,
        r#"#T: {c?:string,({c:"x"}|{c:_|_}),d?:[...#T]}
t:[string]:#T
t:{n0:c:"x",n1:{c:"x",d:[n0]},n2:{c:"x",d:[n1]},n3:{c:"x",d:[n2]},n2:{c:"x",d:[n3]}}"#,
    ] {
        compare(source, &["export", "-"])?;
    }
    Ok(())
}
