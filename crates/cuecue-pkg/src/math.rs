//! `math`: decimal functions from `cuecue-num`, `float64` functions from `cuecue-stdlib`.

pub mod bits;

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Const, Package, Val};
use cuecue_num::{Int, Num, NumError, math as m};
use cuecue_stdlib::math as f;

use crate::arg::{big, bounded, f64_arg, float, from_int, std};

const N: Kind = Kind::NUMBER;
const I: Kind = Kind::INT;

type R = Result<Val, CallError>;

#[allow(clippy::needless_pass_by_value)] // used as `map_err(num_err)`
fn num_err(e: NumError) -> CallError {
    CallError::new(e.to_string())
}

fn num1(c: &mut Call<'_>, g: fn(&Num) -> Result<Num, NumError>) -> R {
    let x = c.num(0)?;
    g(&x).map(Val::num).map_err(num_err)
}

fn to_int(c: &mut Call<'_>, g: fn(&Num) -> Result<Int, NumError>) -> R {
    let x = c.num(0)?;
    g(&x).map(|i| from_int(&i)).map_err(num_err)
}

fn fl1(c: &mut Call<'_>, g: fn(f64) -> f64) -> R {
    Ok(float(g(f64_arg(c, 0)?)))
}

fn fl2(c: &mut Call<'_>, g: fn(f64, f64) -> f64) -> R {
    let x = f64_arg(c, 0)?;
    Ok(float(g(x, f64_arg(c, 1)?)))
}

const CONSTS: [(&str, &str); 10] = [
    (
        "E",
        "2.71828182845904523536028747135266249775724709369995957496696763",
    ),
    (
        "Pi",
        "3.14159265358979323846264338327950288419716939937510582097494459",
    ),
    (
        "Phi",
        "1.61803398874989484820458683436563811772030917980576286213544861",
    ),
    (
        "Sqrt2",
        "1.41421356237309504880168872420969807856967187537694807317667974",
    ),
    (
        "SqrtE",
        "1.64872127070012814684865078781416357165377610071014801157507931",
    ),
    (
        "SqrtPi",
        "1.77245385090551602729816748334114518279754945612238712821380779",
    ),
    (
        "SqrtPhi",
        "1.27201964951406896425242246173749149171560804184009624861664038",
    ),
    (
        "Ln2",
        "0.693147180559945309417232121458176568075500134360255254120680009",
    ),
    (
        "Log2E",
        "1.442695040888963407359924681001892137426645954152985934135449408",
    ),
    (
        "Ln10",
        "2.3025850929940456840179914546843642076011014886287729760333278",
    ),
];

pub fn package() -> Package {
    let mut p = Package::new("math")
        .constant("MaxExp", Const::Int(2_147_483_647))
        .constant("MinExp", Const::Int(-2_147_483_648))
        .constant("MaxPrec", Const::Int(4_294_967_295))
        .constant("ToNearestEven", Const::Int(0))
        .constant("ToNearestAway", Const::Int(1))
        .constant("ToZero", Const::Int(2))
        .constant("AwayFromZero", Const::Int(3))
        .constant("ToNegativeInf", Const::Int(4))
        .constant("ToPositiveInf", Const::Int(5))
        .constant("Below", Const::Int(-1))
        .constant("Exact", Const::Int(0))
        .constant("Above", Const::Int(1))
        .func("Jacobi", &[I, I], I, |c| {
            let (x, y) = (big(c, 0)?, big(c, 1)?);
            Ok(Val::int(f::jacobi(&x, &y).map_err(std)?))
        })
        .constant("MaxBase", Const::Int(62))
        .func("Floor", &[N], I, |c| to_int(c, m::floor))
        .func("Ceil", &[N], I, |c| to_int(c, m::ceil))
        .func("Trunc", &[N], I, |c| to_int(c, m::trunc))
        .func("Round", &[N], I, |c| to_int(c, m::round))
        .func("RoundToEven", &[N], I, |c| to_int(c, m::round_to_even))
        .validator("MultipleOf", &[N, N], |c| {
            let (x, y) = (c.num(0)?, c.num(1)?);
            m::multiple_of(&x, &y).map(Val::bool).map_err(num_err)
        })
        .func("Abs", &[N], N, |c| num1(c, |x| Ok(m::abs(x))))
        .func("Acosh", &[N], N, |c| fl1(c, f::acosh))
        .func("Asin", &[N], N, |c| fl1(c, f::asin))
        .func("Acos", &[N], N, |c| fl1(c, f::acos))
        .func("Asinh", &[N], N, |c| fl1(c, f::asinh))
        .func("Atan", &[N], N, |c| fl1(c, f::atan))
        .func("Atan2", &[N, N], N, |c| fl2(c, f::atan2))
        .func("Atanh", &[N], N, |c| fl1(c, f::atanh))
        .func("Cbrt", &[N], N, |c| num1(c, m::cbrt));
    for (name, text) in CONSTS {
        p = p.constant(name, Const::Number(text, true));
    }
    p.constant(
        "Log10E",
        Const::Number(
            "0.43429448190325182765112891891660508229439700580366656611445378",
            true,
        ),
    )
    .func("Copysign", &[N, N], N, |c| {
        let (x, y) = (c.num(0)?, c.num(1)?);
        Ok(Val::num(m::copysign(&x, &y)))
    })
    .func("Dim", &[N, N], N, |c| {
        let (x, y) = (c.num(0)?, c.num(1)?);
        m::dim(&x, &y).map(Val::num).map_err(num_err)
    })
    .func("Erf", &[N], N, |c| fl1(c, f::erf))
    .func("Erfc", &[N], N, |c| fl1(c, f::erfc))
    .func("Erfinv", &[N], N, |c| fl1(c, f::erfinv))
    .func("Erfcinv", &[N], N, |c| fl1(c, f::erfcinv))
    .func("Exp", &[N], N, |c| num1(c, m::exp))
    .func("Exp2", &[N], N, |c| num1(c, m::exp2))
    .func("Expm1", &[N], N, |c| fl1(c, f::expm1))
    .func("Gamma", &[N], N, |c| fl1(c, f::gamma))
    .func("Hypot", &[N, N], N, |c| fl2(c, f::hypot))
    .func("J0", &[N], N, |c| fl1(c, f::j0))
    .func("Y0", &[N], N, |c| fl1(c, f::y0))
    .func("J1", &[N], N, |c| fl1(c, f::j1))
    .func("Y1", &[N], N, |c| fl1(c, f::y1))
    .func("Jn", &[I, N], N, |c| {
        let n = c.int(0)?;
        Ok(float(f::jn(n, f64_arg(c, 1)?)))
    })
    .func("Yn", &[I, N], N, |c| {
        let n = c.int(0)?;
        Ok(float(f::yn(n, f64_arg(c, 1)?)))
    })
    .func("Ldexp", &[N, I], N, |c| {
        let x = f64_arg(c, 0)?;
        Ok(float(f::ldexp(x, c.int(1)?)))
    })
    .func("Log", &[N], N, |c| num1(c, m::log))
    .func("Log10", &[N], N, |c| num1(c, m::log10))
    .func("Log2", &[N], N, |c| num1(c, m::log2))
    .func("Log1p", &[N], N, |c| fl1(c, f::log1p))
    .func("Logb", &[N], N, |c| fl1(c, f::logb))
    .func("Ilogb", &[N], I, |c| Ok(Val::int(f::ilogb(f64_arg(c, 0)?))))
    .func("Mod", &[N, N], N, |c| fl2(c, f::modulo))
    .func("Pow", &[N, N], N, |c| {
        let (x, y) = (c.num(0)?, c.num(1)?);
        m::pow(&x, &y).map(Val::num).map_err(num_err)
    })
    .func("Pow10", &[I], N, |c| {
        let n = bounded(c, 0, i32::MIN.into(), i32::MAX.into(), "int32")?;
        Ok(Val::num(m::pow10(i32::try_from(n).unwrap_or_default())))
    })
    .func("Remainder", &[N, N], N, |c| fl2(c, f::remainder))
    // A call, not a validator: one-parameter validators cannot be called in cuecue yet.
    .func("Signbit", &[N], Kind::BOOL, |c| {
        Ok(Val::bool(m::signbit(&c.num(0)?)))
    })
    .func("Cos", &[N], N, |c| fl1(c, f::cos))
    .func("Sin", &[N], N, |c| fl1(c, f::sin))
    .func("Sinh", &[N], N, |c| fl1(c, f::sinh))
    .func("Cosh", &[N], N, |c| fl1(c, f::cosh))
    .func("Sqrt", &[N], N, |c| num1(c, |x| Ok(m::sqrt(x))))
    .func("Tan", &[N], N, |c| fl1(c, f::tan))
    .func("Tanh", &[N], N, |c| fl1(c, f::tanh))
}
