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
