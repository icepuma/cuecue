//! The decimal functions of CUE's `math` package (`pkg/math/math.go`, `pkg/math/manual.go`).
//!
//! Functions Go implements on `float64` (trigonometry, `Expm1`, ...) are not here; of those,
//! only [`sqrt`] is given, since IEEE square roots agree everywhere.

use crate::condition::NumError;
use crate::context::{Context, Rounding};
use crate::decimal::{Decimal, Form};
use crate::int::Int;
use crate::num::{Num, NumKind};

type Result<T> = std::result::Result<T, NumError>;

fn decimal_result(r: Result<(Decimal, crate::condition::Condition)>) -> Result<Num> {
    r.map(|(d, _)| Num::from_decimal_result(d))
}

/// `math.Abs`: keeps the kind.
pub fn abs(x: &Num) -> Num {
    Num::new(x.kind(), x.value().abs())
}

/// `math.Copysign`: the magnitude of `x` with the sign bit of `y` (so possibly `-0`).
pub fn copysign(x: &Num, y: &Num) -> Num {
    let mut d = x.value().clone();
    d.negative = y.value().negative;
    Num::new(x.kind(), d)
}

/// `math.Dim`: `max(x - y, 0)`.
pub fn dim(x: &Num, y: &Num) -> Result<Num> {
    let d = x.sub(y)?;
    if d.value().is_negative() {
        return Ok(Num::new(d.kind(), Decimal::zero()));
    }
    Ok(d)
}

/// `math.Signbit`: whether the sign bit is set, including for `-0`.
pub fn signbit(x: &Num) -> bool {
    x.value().is_negative()
}

fn round_to_int(
    x: &Num,
    round: impl FnOnce(&Decimal) -> Result<(Decimal, crate::condition::Condition)>,
) -> Result<Int> {
    let x = x.value();
    if x.form() != Form::Finite {
        return Err(NumError::msg(format!("cannot convert {x} to an integer")));
    }
    let (d, _) = round(x)?;
    let (i, _) = Context::EXACT.round_to_integral_value(&d)?;
    Ok(Int::from_sign_mag(i.negative, i.coeff))
}

/// `math.Floor`.
pub fn floor(x: &Num) -> Result<Int> {
    round_to_int(x, |d| Context::EXACT.floor(d))
}

/// `math.Ceil`.
pub fn ceil(x: &Num) -> Result<Int> {
    round_to_int(x, |d| Context::EXACT.ceil(d))
}

/// `math.Trunc`.
pub fn trunc(x: &Num) -> Result<Int> {
    round_to_int(x, |d| {
        Context::BASE
            .with_rounding(Rounding::Down)
            .round_to_integral_exact(d)
    })
}

/// `math.Round`: half away from zero.
pub fn round(x: &Num) -> Result<Int> {
    round_to_int(x, |d| {
        Context::BASE
            .with_rounding(Rounding::HalfUp)
            .round_to_integral_exact(d)
    })
}

/// `math.RoundToEven`.
pub fn round_to_even(x: &Num) -> Result<Int> {
    round_to_int(x, |d| {
        Context::BASE
            .with_rounding(Rounding::HalfEven)
            .round_to_integral_exact(d)
    })
}

/// `math.MultipleOf`: whether `x` is an integral multiple of `y`.
pub fn multiple_of(x: &Num, y: &Num) -> Result<bool> {
    if y.value().is_zero() {
        Context::BASE.cue_quo(x.value(), y.value())?;
        return Ok(false);
    }
    let (d, _) = Context::EXACT.rem(x.value(), y.value())?;
    Ok(d.is_zero())
}

/// `math.Cbrt`.
pub fn cbrt(x: &Num) -> Result<Num> {
    decimal_result(Context::BASE.cbrt(x.value()))
}

/// `math.Exp`.
pub fn exp(x: &Num) -> Result<Num> {
    decimal_result(Context::BASE.exp(x.value()))
}

/// `math.Exp2`.
pub fn exp2(x: &Num) -> Result<Num> {
    decimal_result(Context::BASE.pow(&Decimal::new(2, 0), x.value()))
}

/// `math.Log`: the natural logarithm. `Log(0)` is `-Infinity`.
pub fn log(x: &Num) -> Result<Num> {
    decimal_result(Context::BASE.ln(x.value()))
}

/// `math.Log10`.
pub fn log10(x: &Num) -> Result<Num> {
    decimal_result(Context::BASE.log10(x.value()))
}

/// `math.Log2`.
pub fn log2(x: &Num) -> Result<Num> {
    let ln2 = Context::BASE
        .ln(&Decimal::new(2, 0))
        .map_or_else(|_| Decimal::default(), |(d, _)| d);
    let (d, _) = Context::BASE.ln(x.value())?;
    decimal_result(Context::BASE.cue_quo(&d, &ln2))
}

/// `math.Pow`.
pub fn pow(x: &Num, y: &Num) -> Result<Num> {
    if y.value().is_zero() {
        return Ok(Num::int(1));
    }
    decimal_result(Context::BASE.pow(x.value(), y.value()))
}

/// `math.Pow10`.
pub fn pow10(n: i32) -> Num {
    Num::from_decimal_result(Decimal::new(1, n))
}

/// `math.Sqrt`, computed on `float64` like Go.
pub fn sqrt(x: &Num) -> Num {
    let f = x.value().to_f64().unwrap_or(f64::NAN);
    Num::new(NumKind::Float, Decimal::from_f64(f.sqrt()))
}
