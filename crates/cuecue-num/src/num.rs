//! CUE numbers: a decimal value plus its kind, with the operators' kind rules.

use crate::condition::{Condition, NumError};
use crate::context::Context;
use crate::decimal::{Decimal, Form};
use crate::int::Int;
use std::cmp::Ordering;
use std::fmt::{self, Write};

/// The kind of a CUE number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumKind {
    Int,
    Float,
}

/// A CUE number (Go's `adt.Num`): an apd decimal and whether it is an `int` or a `float`.
///
/// An `int` always has exponent 0, but like in Go it may be `-0` (from `-1 * 0`) or an infinity
/// (from `math.Log(0)`); a `float` keeps its trailing zeros (`1.50`).
#[derive(Clone, Debug, Hash)]
pub struct Num {
    kind: NumKind,
    value: Decimal,
}

impl Num {
    pub fn new(kind: NumKind, value: Decimal) -> Self {
        Self { kind, value }
    }

    pub fn int(i: i64) -> Self {
        Self::new(NumKind::Int, Decimal::new(i, 0))
    }

    pub fn kind(&self) -> NumKind {
        self.kind
    }

    pub fn is_int(&self) -> bool {
        self.kind == NumKind::Int
    }

    pub fn value(&self) -> &Decimal {
        &self.value
    }

    pub fn into_value(self) -> Decimal {
        self.value
    }

    /// The kind of `a op b` for `+ - *`: the shared kind, `float` if they differ (`numKind`).
    fn result_kind(&self, y: &Self) -> NumKind {
        if self.kind == y.kind {
            self.kind
        } else {
            NumKind::Float
        }
    }

    /// apd arithmetic for kind `k`: exact for integers, 34 digits for floats (`numOp`).
    fn op(
        &self,
        y: &Self,
        k: NumKind,
        f: impl FnOnce(&Context, &Decimal, &Decimal) -> Result<(Decimal, Condition), NumError>,
    ) -> Result<Self, NumError> {
        let ctx = if k == NumKind::Int {
            &Context::EXACT
        } else {
            &Context::BASE
        };
        let (value, _) = f(ctx, &self.value, &y.value)?;
        Ok(Self::new(k, value))
    }

    /// `self + y`. The error is reported by CUE as `failed arithmetic: <error>`.
    pub fn add(&self, y: &Self) -> Result<Self, NumError> {
        self.op(y, self.result_kind(y), Context::add)
    }

    pub fn sub(&self, y: &Self) -> Result<Self, NumError> {
        self.op(y, self.result_kind(y), Context::sub)
    }

    pub fn mul(&self, y: &Self) -> Result<Self, NumError> {
        self.op(y, self.result_kind(y), Context::mul)
    }

    /// `self / y`: an `int` when both are integers and the division is exact, a `float`
    /// otherwise (`NumQuo`).
    pub fn quo(&self, y: &Self) -> Result<Self, NumError> {
        if self.is_int()
            && y.is_int()
            && !y.value.is_zero()
            && self.value.is_finite()
            && y.value.is_finite()
        {
            let (a, b) = (self.int_operand(), y.int_operand());
            if let Ok((q, r)) = a.quo_rem(&b)
                && r.is_zero()
            {
                return Ok(Self::from_int(&q));
            }
        }
        self.op(y, NumKind::Float, Context::cue_quo)
    }

    /// Unary `-`: negates, except that a zero stays positive.
    #[must_use]
    pub fn neg(&self) -> Self {
        Self::new(self.kind, self.value.neg())
    }

    /// Compares by value, as CUE's `<`, `==`, ... on numbers: `1 == 1.0` and `-0 == 0`.
    pub fn compare(&self, y: &Self) -> Ordering {
        self.value.compare(&y.value)
    }

    /// The integer value, rounding to an integral value first (`intOperand`). A `-0` becomes 0.
    fn int_operand(&self) -> Int {
        match Context::EXACT.round_to_integral_value(&self.value) {
            Ok((d, _)) => Int::from_sign_mag(d.negative, d.coeff),
            Err(_) => Int::ZERO,
        }
    }

    /// The integer value of an `int`, or `None` for a float or an infinity.
    pub fn to_int(&self) -> Option<Int> {
        (self.is_int() && self.value.is_finite()).then(|| self.int_operand())
    }

    /// Signed decimal coefficient and exponent, preserving trailing zeros.
    pub fn mant_exp(&self) -> Option<(Int, i32)> {
        let d = &self.value;
        d.is_finite()
            .then(|| (Int::from_sign_mag(d.negative, d.coeff.clone()), d.exponent))
    }

    /// The signed binary significand and exponent, rounded to the given precision.
    pub fn binary_mant_exp(&self, precision: u32) -> Option<(Int, i64)> {
        let f = crate::binary::BigFloat::from_decimal_abs(&self.value, precision)?;
        Some((Int::from_sign_mag(self.value.negative, f.m), f.e))
    }

    /// Go CUE's float64 result and range status. In-range decimals return Equal.
    pub fn float64_with_range(&self) -> Option<(f64, Ordering)> {
        use std::cmp::Ordering::{Equal, Greater, Less};
        use std::sync::LazyLock;

        // CUE compares the decimal to these 40-digit bounds before rounding to binary.
        static MIN: LazyLock<Decimal> = LazyLock::new(|| {
            "4.940656458412465441765687928682213723651e-324"
                .parse()
                .expect("minimum f64")
        });
        static MAX: LazyLock<Decimal> = LazyLock::new(|| {
            "1.797693134862315708145274237317043567981e+308"
                .parse()
                .expect("maximum f64")
        });
        let d = self.value();
        if d.is_zero() {
            return Some((0.0, Equal));
        }
        let abs = d.abs();
        if abs.compare(&MIN) == Less {
            return Some(if d.is_negative() {
                (-0.0, Greater)
            } else {
                (0.0, Less)
            });
        }
        if abs.compare(&MAX) == Greater {
            return Some(if d.is_negative() {
                (f64::NEG_INFINITY, Less)
            } else {
                (f64::INFINITY, Greater)
            });
        }
        d.to_f64().map(|f| (f, Equal))
    }

    pub fn from_int(i: &Int) -> Self {
        let (neg, mag) = i.to_sign_mag();
        Self::new(NumKind::Int, Decimal::from_parts(neg, mag, 0))
    }

    fn int_div_op(
        &self,
        y: &Self,
        f: impl FnOnce(&Int, &Int) -> Result<Int, NumError>,
    ) -> Result<Self, NumError> {
        if y.value.is_zero() {
            return Err(NumError::msg("division by zero"));
        }
        f(&self.int_operand(), &y.int_operand()).map(|i| Self::from_int(&i))
    }

    /// CUE's `div(x, y)`: Euclidean division of integers.
    pub fn int_div(&self, y: &Self) -> Result<Self, NumError> {
        self.int_div_op(y, Int::div)
    }

    /// CUE's `mod(x, y)`: Euclidean modulus, never negative.
    pub fn int_mod(&self, y: &Self) -> Result<Self, NumError> {
        self.int_div_op(y, Int::modulo)
    }

    /// CUE's `quo(x, y)`: truncated division.
    pub fn int_quo(&self, y: &Self) -> Result<Self, NumError> {
        self.int_div_op(y, Int::quo)
    }

    /// CUE's `rem(x, y)`: truncated remainder, with the sign of `x`.
    pub fn int_rem(&self, y: &Self) -> Result<Self, NumError> {
        self.int_div_op(y, Int::rem)
    }

    /// The number a builtin returning an apd decimal yields: an `int` if the value is integral,
    /// a `float` otherwise (Go's `convert` of a `*apd.Decimal`). So `math.Pow(2, 3)` is `8`.
    pub fn from_decimal_result(d: Decimal) -> Self {
        match Context::BASE.round_to_integral_exact(&d) {
            Ok((i, res)) if !res.inexact() => Self::new(NumKind::Int, i),
            Err(_) if d.form != Form::Finite => Self::new(NumKind::Int, d),
            _ => Self::new(NumKind::Float, d),
        }
    }

    /// Appends the result of CUE's `Value.AppendFloat`. Precision counts significant
    /// digits. For `f`, CUE adds the digits before the decimal point to that count.
    pub fn append_float(&self, out: &mut Vec<u8>, format: u8, precision: i64) -> fmt::Result {
        struct Buffer<'a>(&'a mut Vec<u8>);
        impl Write for Buffer<'_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                self.0.extend_from_slice(s.as_bytes());
                Ok(())
            }
        }
        if self.value.form == Form::Infinite {
            out.extend_from_slice(if self.value.negative { "-∞" } else { "∞" }.as_bytes());
            return Ok(());
        }
        let mut d = self.value.clone();
        let mut digits = precision;
        if format == b'f' {
            let places = d.num_digits() + i64::from(d.exponent);
            digits = digits.wrapping_add(places.max(0));
        }
        // Go converts the signed sum to uint32 even for negative precision.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ctx = Context::BASE.with_precision(digits as u32);
        ctx.round_in_place(&mut d);
        if d.is_finite() && !matches!(format, b'e' | b'E' | b'f' | b'g' | b'G') {
            out.extend_from_slice(&[b'%', format]);
            return Ok(());
        }
        d.write_format(&mut Buffer(out), format)
    }

    /// Writes the number as `cue export` writes it to JSON (and YAML): apd's `%G` form, so
    /// `1.0`, `1E+10`, `-0`, and an integral float such as `math.Sqrt(4)` as `2`.
    pub fn write_json(&self, out: &mut impl Write) -> fmt::Result {
        self.value.write_format(out, b'G')
    }

    pub fn to_json(&self) -> String {
        let mut s = String::new();
        self.write_json(&mut s).unwrap_or(());
        s
    }

    /// The number as CUE syntax, as `cue export --out cue` and `cue eval` print it: a float
    /// always has a `.` or an exponent (`2.0`), and the exponent is lowercase (`1e+10`).
    pub fn to_cue(&self) -> String {
        let mut s = self.to_json();
        match self.kind {
            NumKind::Float => {
                if !s.contains(['e', 'E', '.']) {
                    s.push_str(".0");
                }
                if s.contains('E') {
                    s.make_ascii_lowercase();
                }
            }
            NumKind::Int => {
                if s.find('E').is_some_and(|p| p + 1 < s.len()) {
                    s.make_ascii_lowercase();
                }
            }
        }
        s
    }
}

impl fmt::Display for Num {
    /// The CUE syntax form; see [`Num::to_cue`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_cue())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_float_preserves_the_prefix_and_decimal_precision() {
        for (value, format, precision, expected) in [
            (Decimal::new(12345, -3), b'f', 2, "12.35"),
            (Decimal::new(12345, -6), b'f', 2, "0.012"),
            (Decimal::new(9999, -3), b'f', 2, "10.0"),
            (Decimal::new(12345, 0), b'f', -1, "12350"),
            (Decimal::new(12345, 0), b'g', -1, "12345"),
            (Decimal::new(-125, -2), b'E', 2, "-1.3E+0"),
            (Decimal::new(150, -2), b'e', 0, "1.50e+0"),
            (Decimal::new(1, -6), b'G', 0, "0.000001"),
            (Decimal::new(1, -7), b'g', 0, "1e-7"),
            (Decimal::new(1, 2), b'G', 0, "1E+2"),
            (Decimal::new(-1, 0), b'x', 0, "%x"),
            (Decimal::infinity(false), b'f', 0, "∞"),
            (Decimal::infinity(true), b'x', 0, "-∞"),
        ] {
            let mut out = b"a=".to_vec();
            Num::new(NumKind::Float, value)
                .append_float(&mut out, format, precision)
                .expect("format decimal");
            assert_eq!(out, format!("a={expected}").as_bytes());
        }
    }
}
