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
