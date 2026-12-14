//! `math` and `math/bits` oracle dispatch.

use crate::common::{Res, big, int};
use cuecue_stdlib::StdError;
use cuecue_stdlib::math::{self, bits};
use serde_json::{Value, json};

fn f(v: &Value) -> f64 {
    match v {
        Value::Object(o) => o["cue"].as_str().expect("cue").parse().expect("float"),
        _ => v.to_string().parse().expect("number"),
    }
}

fn num(x: f64) -> Value {
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

fn int_json(i: &dashu_int::IBig) -> Value {
    serde_json::from_str(&i.to_string()).expect("number")
}

/// The evaluator's error for a negative `uint` argument.
fn uint(v: &Value, arg: usize) -> Result<usize, StdError> {
    let i = int(v);
    usize::try_from(i).map_err(|_| {
        StdError::new(format!(
            "cannot use {i} (type int) as uint in argument {arg}"
        ))
    })
}

pub(crate) fn call(name: &str, a: &[Value]) -> Option<Res> {
    if let Some(fname) = name.strip_prefix("bits.") {
        return Some(match fname {
            "Lsh" => uint(&a[1], 1).map(|n| int_json(&bits::lsh(&big(&a[0]), n))),
            "Rsh" => uint(&a[1], 1).map(|n| int_json(&bits::rsh(&big(&a[0]), n))),
            "At" => uint(&a[1], 1)
                .and_then(|i| bits::at(&big(&a[0]), i as u64))
                .map(|b| json!(b)),
            "Set" => {
                bits::set(&big(&a[0]), int(&a[1]), int(&a[2]).cast_unsigned()).map(|v| int_json(&v))
            }
            "And" => Ok(int_json(&bits::and(&big(&a[0]), &big(&a[1])))),
            "Or" => Ok(int_json(&bits::or(&big(&a[0]), &big(&a[1])))),
            "Xor" => Ok(int_json(&bits::xor(&big(&a[0]), &big(&a[1])))),
            "Clear" => Ok(int_json(&bits::clear(&big(&a[0]), &big(&a[1])))),
            "OnesCount" => Ok(json!(bits::ones_count(&big(&a[0])))),
            "Len" => Ok(json!(bits::len(&big(&a[0])))),
            _ => return None,
        });
    }
    let fname = name.strip_prefix("math.")?;
    Some(match fname {
        "Jacobi" => math::jacobi(&big(&a[0]), &big(&a[1])).map(|j| json!(j)),
        "Ilogb" => Ok(json!(math::ilogb(f(&a[0])))),
        "Jn" => Ok(num(math::jn(int(&a[0]), f(&a[1])))),
        "Yn" => Ok(num(math::yn(int(&a[0]), f(&a[1])))),
        "Ldexp" => Ok(num(math::ldexp(f(&a[0]), int(&a[1])))),
        "Atan2" => Ok(num(math::atan2(f(&a[0]), f(&a[1])))),
        "Hypot" => Ok(num(math::hypot(f(&a[0]), f(&a[1])))),
        "Mod" => Ok(num(math::modulo(f(&a[0]), f(&a[1])))),
        "Remainder" => Ok(num(math::remainder(f(&a[0]), f(&a[1])))),
        _ => {
            let g: fn(f64) -> f64 = match fname {
                "Acosh" => math::acosh,
                "Asin" => math::asin,
                "Acos" => math::acos,
                "Asinh" => math::asinh,
                "Atan" => math::atan,
                "Atanh" => math::atanh,
                "Erf" => math::erf,
                "Erfc" => math::erfc,
                "Erfinv" => math::erfinv,
                "Erfcinv" => math::erfcinv,
                "Expm1" => math::expm1,
                "Gamma" => math::gamma,
                "J0" => math::j0,
                "Y0" => math::y0,
                "J1" => math::j1,
                "Y1" => math::y1,
                "Log1p" => math::log1p,
                "Logb" => math::logb,
                "Cos" => math::cos,
                "Sin" => math::sin,
                "Sinh" => math::sinh,
                "Cosh" => math::cosh,
                "Sqrt" => math::sqrt,
                "Tan" => math::tan,
                "Tanh" => math::tanh,
                _ => return None,
            };
            Ok(num(g(f(&a[0]))))
        }
    })
}
