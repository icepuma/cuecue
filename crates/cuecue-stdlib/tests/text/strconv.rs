use crate::harness::{Outcome, check, i, ok, res, s, same_json};
use cuecue_stdlib::text::strconv as sc;
use dashu_int::IBig;
use serde_json::Value;

fn big(v: &Value) -> IBig {
    v.to_string().parse().expect("integer argument")
}

/// CUE converts the `rune` argument to `int32` before calling.
fn rune(v: &Value) -> Option<i64> {
    let r = i(v);
    i32::try_from(r).is_ok().then_some(r)
}

fn int_out(r: Result<IBig, cuecue_stdlib::StdError>) -> Option<Outcome> {
    res(r.map(|i| i.to_string()))
}

fn call(f: &str, a: &[Value]) -> Option<Outcome> {
    match f {
        "ParseBool" => res(sc::parse_bool(s(&a[0]))),
        "FormatBool" => ok(sc::format_bool(a[0].as_bool().expect("bool"))),
        "ParseFloat" => res(sc::parse_float(s(&a[0]), i(&a[1]))),
        "ParseNumber" => res(sc::parse_number(s(&a[0]))),
        "ParseInt" => int_out(sc::parse_int(s(&a[0]), i(&a[1]), i(&a[2]))),
        "ParseUint" => int_out(sc::parse_uint(s(&a[0]), i(&a[1]), i(&a[2]))),
        "Atoi" => int_out(sc::atoi(s(&a[0]))),
        "FormatInt" => res(sc::format_int(&big(&a[0]), i(&a[1]))),
        "FormatUint" => res(sc::format_uint(&big(&a[0]), i(&a[1]))),
        "FormatFloat" => {
            let fmt = match &a[1] {
                Value::String(f) => sc::float_format_from_str(f),
                Value::Number(n) => sc::float_format_from_int(n.as_i64().expect("int")),
                v if v["$cue"] == "true" => {
                    Err(cuecue_stdlib::StdError::new("unexpected kind bool"))
                }
                v if v["$cue"] == "1.0" => {
                    Err(cuecue_stdlib::StdError::new("unexpected kind float"))
                }
                _ => return None,
            };
            let f = a[0].as_f64()?;
            res(fmt.and_then(|fmt| sc::format_float(f, fmt, i(&a[2]), i(&a[3]))))
        }
        "Quote" => ok(sc::quote(s(&a[0]))),
        "QuoteToASCII" => ok(sc::quote_to_ascii(s(&a[0]))),
        "QuoteToGraphic" => ok(sc::quote_to_graphic(s(&a[0]))),
        "QuoteRune" => ok(sc::quote_rune(rune(&a[0])?)),
        "QuoteRuneToASCII" => ok(sc::quote_rune_to_ascii(rune(&a[0])?)),
        "QuoteRuneToGraphic" => ok(sc::quote_rune_to_graphic(rune(&a[0])?)),
        "IsPrint" => ok(sc::is_print(rune(&a[0])?)),
        "IsGraphic" => ok(sc::is_graphic(rune(&a[0])?)),
        "Unquote" => res(sc::unquote(s(&a[0]))),
        _ => unreachable!("unknown function {f}"),
    }
}

/// Numbers are compared by value for floats and by exact text for integers and decimals.
fn same(f: &str, want: &str, got: &Value) -> bool {
    match (f, got) {
        ("ParseFloat", Value::Number(n)) => want.parse::<f64>().ok() == n.as_f64(),
        ("ParseNumber" | "ParseInt" | "ParseUint" | "Atoi", Value::String(g)) => want == g,
        _ => same_json(f, want, got),
    }
}

#[test]
fn strconv_agrees_with_cue() {
    check("strconv", call, same);
}
