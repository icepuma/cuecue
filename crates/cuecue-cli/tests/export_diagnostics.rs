//! Export diagnostics for patterns, builtin calls and source positions.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;

fn compare(source: &str, success: bool) -> io::Result<()> {
    let args = &["export", "-"];
    let go = stdin::run_with_experiment("cue", args, source, "")?;
    assert_eq!(
        go.status.code(),
        Some(i32::from(!success)),
        "{source} {go:?}"
    );
    let rust = stdin::run_with_experiment(env!("CARGO_BIN_EXE_cuecue"), args, source, "")?;
    assert_eq!(rust, go, "{source}");
    Ok(())
}

#[test]
fn filter_errors_reach_the_owner_before_matching() -> io::Result<()> {
    for source in [
        "x: {[{}.z]:1}",
        "x: {[x.z]:1}\ny:x",
        "x: {[y.z]:1}\ny:x",
        "x: {[{}.z]:1, a:42}",
        "x: {[{}.z]:1, [{}.w]:2}",
        "x: {[or(t.z)]:1}\nt: {}",
        "x: {[_a]:1}\n_a: {}.z",
        "x: {[1/0]:1}",
        "x: {[1 & 2]:1}",
        "x: {[_|_]:1}",
        "x: {[or([])]:1}",
    ] {
        compare(source, false)?;
    }
    for source in [
        "x: {[1/0]:1} | {}",
        "x: {[string|1/0]:1, a:1}",
        "x: {[x]:1}",
        "x: {[y]:1}\ny:x",
        "x: {[y]:1, a:2}\ny:x",
        "x: {[y]:1}\ny:z\nz:x",
    ] {
        compare(source, true)?;
    }
    Ok(())
}

#[test]
fn regexp_errors_require_a_label_that_reaches_the_bound() -> io::Result<()> {
    for source in [
        r#"x: {[=~")"]: 1}"#,
        r#"x: {[=~")"]: 1, _hidden:2, #D:3}"#,
        r#"x: {[=~"x" & =~")"]: 1, y:2}"#,
    ] {
        compare(source, true)?;
    }
    for source in [
        r#"x: {[=~")"]: 1, a:2}"#,
        r#"x: {[!~")"]: 1, a?:1}"#,
        r#"x: {[=~"x" & =~")"]: 1, x:2}"#,
    ] {
        compare(source, false)?;
    }
    Ok(())
}

#[test]
fn failed_patterns_propagate_through_inline_comprehensions() -> io::Result<()> {
    for source in [
        "x:{[{}.missing]:1}\na: or([for k,_ in x {k}])",
        "x:{[or(t.z)]:1}\nt: [_]:[...or([for a,_ in x {a}])]\nt: y:[\"a\",\"b\"]",
        "x:{[{}.missing]:1}\nl:[for k,_ in x {k}]\na: or(l)",
        "a: or([if {}.foo {1}])",
        "a: or([if bool {1}])",
        "a: or([for k,_ in {}.z {k}], 1)",
        "a: or([if 1/0 {1}])",
        "a: close([if {}.foo {1}])",
        "a: matchN(1,1,[if {}.foo {1}])",
    ] {
        compare(source, false)?;
    }
    Ok(())
}

#[test]
fn argument_failures_precede_signature_checks() -> io::Result<()> {
    for source in [
        "import \"encoding/hex\"\nimport \"crypto/ed25519\"\nx: ed25519.Valid(hex.Decode(\"a\"))",
        "import \"math/bits\"\nx: bits.Rsh({}.x)",
        "import \"math/bits\"\nx: bits.Rsh(1/0, 1/0, 2)",
        "import \"math/bits\"\nx: bits.Rsh(1/0, 1/0)",
        "import \"math/bits\"\nx: bits.Rsh(true, 1/0)",
        "import \"math/bits\"\nx: bits.Rsh(1|2)",
        "import \"math/bits\"\nx: bits.Rsh(1, 2, 3)",
        "import \"math/bits\"\nx: bits.Rsh(*1|2)",
        "x: len({}.x, 1)",
        "x: error({}.x, 1)",
    ] {
        compare(source, false)?;
    }
    Ok(())
}

#[test]
fn unary_operators_use_the_validator_parameter_kind() -> io::Result<()> {
    for source in [
        "import \"list\"\nx: !list.UniqueItems()",
        "import \"list\"\nx: -list.MaxItems(2)",
        "import \"strings\"\nx: !strings.MinRunes(1)",
    ] {
        compare(source, false)?;
    }
    Ok(())
}

#[test]
fn duration_overflow_reports_the_signed_64_bit_target() -> io::Result<()> {
    for n in ["9223372036854775808", "-9223372036854775809"] {
        compare(
            &format!("import \"time\"\nx: time.FormatDuration({n})"),
            false,
        )?;
    }
    Ok(())
}

#[test]
fn interpolation_preserves_evaluation_error_order() -> io::Result<()> {
    for source in [
        "a: {}\nx: \"\\(a.b)\\(a.b)\"\n",
        "a: {}\nx: '\\(a.b)\\(a.b)'\n",
        "a: {}\nx: \"\\(a.b)\\(a.c)\\(a.b)\"\n",
        "a: {}\nx: \"\\(a.b)\\(1/0)\"\n",
        "a: {}\nx: \"\\(a.b)\\(1/0)\\(a.b)\"\n",
        "a: {}\nx: \"\\(a.b)\\(a.b+1)\"\n",
        "a: {}\nx: \"\\(a.b+1)\\(a.b)\"\n",
    ] {
        compare(source, false)?;
    }
    // A resolver or failed argument records an error during evaluation.
    // Arithmetic and the error builtin return a bottom instead.
    for expr in [
        "a.b.c",
        r#"a["b"]"#,
        "[1][2]",
        r#"[1]["b"]"#,
        "close({}).b",
        "(1).b",
        "len()",
        "len(2)",
        "len(a.b)",
        "len(1/0)",
        r#"error("abc")"#,
        "-false",
        "-int",
        "-(1/0)",
        "-a.b",
        "1/0",
        "a.b+1",
    ] {
        compare(&format!("a: {{}}\nx: \"\\({expr})\\({expr})\"\n"), false)?;
    }
    Ok(())
}

#[test]
fn builtin_result_fields_preserve_scalar_sources() -> io::Result<()> {
    for source in [
        "import \"net\"\nx: net.ParseCIDR(\"1.2.3.4/32\")\nx: net.ParseCIDR(\"1.2.3.4/16\")\n",
        "import \"net\"\nx: net.ParseCIDR(\"1.2.3.4/32\")\nx: {prefix_len:2}\n",
        "import \"strings\"\nx: strings.Split(\"a,b\",\",\")\nx: strings.Split(\"c,d\",\",\")\n",
        "import \"strings\"\nx: strings.Split(\"a,b\",\",\")\nx: [\"c\",\"d\"]\n",
        "import \"list\"\nx: list.Repeat([\"a\"],1)\nx: [2]\n",
        "import \"list\"\nx: list.Concat([[\"a\"]])\nx: [2]\n",
        "import \"strings\"\nx: strings.Split(\"a\",\",\")\nx: [2]\n",
        "import \"regexp\"\nx: regexp.FindAll(\".\", \"a\", -1)\nx: [2]\n",
        "import \"regexp\"\nx: regexp.FindNamedSubmatch(\"(?P<a>.)\",\"a\")\nx: {a:2}\n",
        "import \"regexp\"\nx: regexp.FindAllNamedSubmatch(\"(?P<a>.)\",\"a\",-1)\nx: [{a:2}]\n",
        "import \"encoding/json\"\nx: json.Unmarshal(\"[1]\")\nx: [2]\n",
        "import \"encoding/json\"\nx: json.Unmarshal(\"{\\\"a\\\":1}\")\nx: {a:2}\n",
        "import \"list\"\na: 2\nx: list.Range(0,3,1)\nx: [10,11,12]\n",
        "import \"list\"\na: 2\nx: list.Range(1+1,5,1)\nx: [10,11,12]\n",
        "import \"list\"\na: 2\nx: list.Range(a,5,1)\nx: [10,11,12]\n",
        "import \"list\"\na: 2\nx: list.Range(+2,5,1)\nx: [10,11,12]\n",
        "import \"net\"\na: net.ParseCIDR(\"1.2.3.4/32\")\nx: a\nx: {prefix_len:1}\n",
        "import \"net\"\nx: {prefix_len:1}\nx: net.ParseCIDR(\"1.2.3.4/32\")\n",
    ] {
        compare(source, false)?;
    }
    Ok(())
}

#[test]
fn validator_comparison_detects_schema_reentry() -> io::Result<()> {
    for source in [
        "c: matchN(1, [{d: x}])\nc: matchN(1, [{d: x}])\nc:{}\nx:c",
        "c: matchN(1, [{d: c}])\nc: matchN(1, [{d: c}])",
        "c: matchN(1, [{d: 1/0}])\nc: matchN(1, [{d: 1/0}])",
        "q:[{d:1}]\nc:matchN(1,q)",
        "_q:1\nc:matchN(_q,[{}])",
        "c: matchN(1, [{d: c}])\nc:d:{}\nc: matchN(1, [{d: c}])\nc:{}",
        "c: matchN(1, [{d: c}])\nc: matchN(1, [{d: c}])\nc:{}",
        "c: matchN(1, [{d: c}])\nc: matchN(1, [{d: c}])\nc:2",
        "c: matchN(1, [{d: c}])\nc:d:{}\nc: matchN(1, [{e: c}])",
        "c: matchN(1, [{d: c}])\nc:d:{}\nc: matchN(2, [{d: c}])",
        "c: matchN(1, [{d: c}])\nc:d:{}",
    ] {
        compare(source, false)?;
    }
    for source in [
        "c: matchN(1, [{d: c}])\nc:{}",
        "c: matchN(1, [{d?: c}])\nc: matchN(1, [{d?: c}])\nc:{}",
        "c: matchN(1, [{d: int}])\nc: matchN(1, [{d: int}])\nc:{d:1}",
    ] {
        compare(source, true)?;
    }
    Ok(())
}

#[test]
fn validator_expressions_name_arguments_and_failures_show_values() -> io::Result<()> {
    for source in [
        "import \"list\"\nX: list.IsSorted(list.Descending)",
        "import \"list\"\nX: list.IsSorted(list.Descending)\nX: [\"A\", \"B\", \"C\"]",
        "import \"list\"\n_cmp:list.Descending\nX: list.IsSorted(_cmp)",
        "import \"list\"\n_cmp:list.Descending\nX: list.IsSorted(_cmp)\nX: [\"A\", \"B\", \"C\"]",
    ] {
        compare(source, false)?;
    }
    Ok(())
}

fn compare_pair(imports: &str, fields: &str, expr: &str, value: &str) -> io::Result<()> {
    compare(
        &format!(
            r#"{imports}Y: {fields}
X: {expr}
#X: {{
    if Y.a == _|_ {{a:""}}
    if Y.a != _|_ {{a:Y.a}}
    if Y.b == _|_ {{b:""}}
    if Y.b != _|_ {{b:Y.b}}
}}
Y: {{
    if #Y.a != _|_ {{a:#Y.a}}
    if #Y.b != _|_ {{b:#Y.b}}
}}
#Y: {value}
"#,
        ),
        false,
    )
}

#[test]
fn scalar_reads_keep_errors_for_all_pending_fields() -> io::Result<()> {
    for (fields, expr) in [
        ("{}", "#X.a + #X.b"),
        ("{}", "#X.b + #X.a"),
        (r#"{a:"x"}"#, "#X.a + #X.b"),
        (r#"{b:"y"}"#, "#X.a + #X.b"),
    ] {
        compare_pair(
            "import \"regexp\"\n",
            fields,
            expr,
            r#"regexp.FindNamedSubmatch("(?P<a>.)(?P<b>.)", X)"#,
        )?;
    }
    Ok(())
}

#[test]
fn guard_reads_distinguish_direct_and_indirect_cycles() -> io::Result<()> {
    for first in ["b.n", "b.n+1", "len(b.n)", "b.n[0]", "(b.n&1)"] {
        for second in ["a.n", "a.n+1"] {
            compare(
                &format!("a: {{if {first} == _|_ {{n:1}}}}\nb: {{if {second} == _|_ {{n:1}}}}"),
                false,
            )?;
        }
    }
    compare(
        r#"Y: {}
X: #X.a
#X: {
    if Y.a == _|_ {a:""}
    if Y.a != _|_ {a:Y.a}
}
Y: {if #Y.a != _|_ {a:#Y.a}}
#Y: len(X)
"#,
        false,
    )
}

#[test]
fn sibling_guards_run_before_their_arcs_are_frozen() -> io::Result<()> {
    for value in [
        "X",
        r#"X+"""#,
        "len(X)",
        "{a:X}",
        "{if X != _|_ {a:X}}",
        "{[X]:1}",
        "X.a",
        "[X][0]",
    ] {
        compare_pair("", "{}", "#X.a + #X.b", value)?;
    }
    Ok(())
}

#[test]
fn lookup_waits_for_the_resolver_that_supplies_its_value() -> io::Result<()> {
    for before in ["", "Y: {}\n"] {
        for value in ["X", "len(X)", r#"X+"""#, "#X.a", "len(#X.a)"] {
            compare(
                &format!(
                    r#"{before}X: #X.a
#X: {{if Y.a == _|_ {{a:""}}}}
Y: {{if #Y.a != _|_ {{a:#Y.a}}}}
#Y: {value}
"#,
                ),
                false,
            )?;
        }
    }
    Ok(())
}

#[test]
fn scalar_cycles_keep_the_first_operand_while_a_selector_waits() -> io::Result<()> {
    for source in [
        "#Y:X+\"\"\nX:#Y.a",
        "X:#Y.a\n#Y:X+X",
        "X:#Y.a\nY:X+X\n#Y:X+X",
        "#Y:X+X\nX:#Y.a",
        "X:#Y.a\n#Y:X+Z\nZ:#Y.a+1",
        "X:#Y.a\n#Y:X+Z\nZ:X",
        "X:#Y.a\n#Y:X+Z\nZ:#Y",
        "X:#Y.a\n#Y:X+\"\"\nZ:#Y.b",
        "X:#Y.a\nZ:#Y.b\n#Y:X+\"\"",
    ] {
        compare(source, false)?;
    }
    Ok(())
}

#[test]
fn scalar_cycles_follow_selector_and_operand_order() -> io::Result<()> {
    let x = "X:#Y.a";
    let z = "Z:#Y.b";
    for y in ["#Y:X+Z", "#Y:Z+X"] {
        for fields in [
            [x, y, z],
            [x, z, y],
            [y, x, z],
            [y, z, x],
            [z, x, y],
            [z, y, x],
        ] {
            compare(&fields.join("\n"), false)?;
        }
    }
    Ok(())
}

#[test]
fn independent_inline_selectors_keep_their_own_errors_before_sorting() -> io::Result<()> {
    // When multiple errors share a primary position the number of
    // independent failures affects which secondary positions survive.
    compare(
        r"inline: {
    small: f: {n:int, out:1/0}
    medium: {
        f2: (f & {n:2}).out
        fRec: {nn:int, out:(f & {n:nn}).out}
        f: {n:int, out:(fRec & {nn:n-1}).out}
    }
    patterns: n: 1/0
    acrossFields: fail1: {
        f: {in:number, out:in+1}
        k00: 0
        k10: (f & {in:k00}).out
        k20: (f & {in:k10}).out
        k30: (f & {in:k20}).out
        k10: (f & {in:k30}).out
    }
    acrossFields: ok1: f: {in:number, out:in}
}
",
        false,
    )
}
