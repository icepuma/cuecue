//! An arbitrary-precision decimal, a port of `github.com/cockroachdb/apd/v3`'s `Decimal`.
//!
//! The value is `(-1)^negative × coeff × 10^exponent`. Like apd, the representation is not
//! normalised: `1.0` and `1.00` are different decimals that compare equal, and a zero can be
//! negative. The coefficient is a [`dashu_int::UBig`], which stores values below 2^128 (38
//! digits, so every result rounded to CUE's 34-digit precision) inline without allocating.

// The ported apd code keeps apd's short names (d, x, y, z, ...) to ease comparison.
#![allow(clippy::many_single_char_names)]

mod arith;
mod consts;
mod format;
mod parse;
mod transcendental;

use crate::condition::Condition;
use crate::context::{Context, MAX_EXPONENT, MIN_EXPONENT};
use dashu_int::UBig;
use dashu_int::ops::BitTest;
use dashu_int::ops::DivRem;
pub(crate) use parse::parse_digits;
use std::borrow::Cow;
use std::cmp::Ordering;

/// The form of a decimal: a finite number, an infinity or a NaN.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Form {
    #[default]
    Finite,
    Infinite,
    /// A signaling NaN; operations on it raise `invalid operation`.
    NaNSignaling,
    NaN,
}

/// An arbitrary-precision decimal number with apd's semantics.
///
/// There is deliberately no `PartialEq`: apd decimals compare by value with
/// [`Decimal::compare`], while the representation (`1.0` vs `1.00`) is observable when formatted.
#[derive(Clone, Debug, Default, Hash)]
pub struct Decimal {
    pub(crate) coeff: UBig,
    pub(crate) exponent: i32,
    pub(crate) negative: bool,
    pub(crate) form: Form,
}

impl Decimal {
    /// `coeff × 10^exponent`.
    pub fn new(coeff: i64, exponent: i32) -> Self {
        Self {
            coeff: UBig::from(coeff.unsigned_abs()),
            exponent,
            negative: coeff < 0,
            form: Form::Finite,
        }
    }

    pub(crate) const fn from_parts(negative: bool, coeff: UBig, exponent: i32) -> Self {
        Self {
            coeff,
            exponent,
            negative,
            form: Form::Finite,
        }
    }

    pub(crate) const fn special(form: Form, negative: bool) -> Self {
        Self {
            coeff: UBig::ZERO,
            exponent: 0,
            negative,
            form,
        }
    }

    pub(crate) const fn nan() -> Self {
        Self::special(Form::NaN, false)
    }

    pub(crate) const fn infinity(negative: bool) -> Self {
        Self::special(Form::Infinite, negative)
    }

    pub(crate) const fn zero() -> Self {
        Self::from_parts(false, UBig::ZERO, 0)
    }

    pub(crate) const fn one() -> Self {
        Self::from_parts(false, UBig::ONE, 0)
    }

    pub fn form(&self) -> Form {
        self.form
    }

    pub fn exponent(&self) -> i32 {
        self.exponent
    }

    /// The sign bit; also set for a negative zero.
    pub fn is_negative(&self) -> bool {
        self.negative
    }

    pub fn is_finite(&self) -> bool {
        self.form == Form::Finite
    }

    /// -1, 0 or 1. Only finite decimals are zero; NaNs report their sign bit.
    pub fn sign(&self) -> i32 {
        if self.is_zero() {
            0
        } else if self.negative {
            -1
        } else {
            1
        }
    }

    pub fn is_zero(&self) -> bool {
        self.form == Form::Finite && self.coeff.is_zero()
    }

    /// The number of decimal digits of the coefficient (1 for zero).
    pub fn num_digits(&self) -> i64 {
        num_digits(&self.coeff)
    }

    /// `-self`. A zero result is positive (apd's `Decimal.Neg`, used by CUE's unary minus).
    #[must_use]
    pub fn neg(&self) -> Self {
        let mut d = self.clone();
        d.negative = !d.is_zero() && !d.negative;
        d
    }

    /// `|self|`.
    #[must_use]
    pub fn abs(&self) -> Self {
        let mut d = self.clone();
        d.negative = false;
        d
    }

    /// Compares by numeric value (apd's `Decimal.Cmp`): `1.0 == 1.00` and `-0 == 0`. NaNs are not
    /// ordered meaningfully; CUE never yields one as a value.
    pub fn compare(&self, x: &Self) -> Ordering {
        let ds = self.sign();
        let xs = x.sign();
        if ds != xs {
            return ds.cmp(&xs);
        }
        if ds == 0 {
            return Ordering::Equal;
        }
        let flip = |o: Ordering| if ds < 0 { o.reverse() } else { o };
        match (self.form == Form::Infinite, x.form == Form::Infinite) {
            (true, true) => return Ordering::Equal,
            (true, false) => return flip(Ordering::Greater),
            (false, true) => return flip(Ordering::Less),
            (false, false) => {}
        }
        if self.exponent == x.exponent {
            return flip(self.coeff.cmp(&x.coeff));
        }
        let dn = self.num_digits() + i64::from(self.exponent);
        let xn = x.num_digits() + i64::from(x.exponent);
        if dn != xn {
            return flip(dn.cmp(&xn));
        }
        // Same adjusted exponent, so the scale difference is at most the digit count.
        let o = if self.exponent < x.exponent {
            let shift = i64::from(x.exponent) - i64::from(self.exponent);
            self.coeff.cmp(&(&x.coeff * pow10(shift).as_ref()))
        } else {
            let shift = i64::from(self.exponent) - i64::from(x.exponent);
            (&self.coeff * pow10(shift).as_ref()).cmp(&x.coeff)
        };
        flip(o)
    }

    /// Convert an integral decimal to a signed integer, as in apd's `Decimal.Int64`.
    pub fn int64(&self) -> Result<i64, String> {
        if !self.is_finite() {
            return Err(format!("{self} is not finite"));
        }
        let (int, frac) = self.modf();
        if !frac.is_zero() {
            return Err(format!("{self}: has fractional part"));
        }
        if int.is_zero() {
            return Ok(0);
        }
        if int.num_digits() + i64::from(int.exponent) <= 19 {
            let mag = int.coeff * pow10(i64::from(int.exponent)).as_ref();
            if let Some(i) = crate::Int::from_sign_mag(int.negative, mag).to_i64() {
                return Ok(i);
            }
        }
        let why = if self.negative {
            "less than min"
        } else {
            "greater than max"
        };
        Err(format!("{self}: {why} int64"))
    }

    /// Splits into integral and fractional parts, both with the sign of `self` (apd's `Modf`).
    pub(crate) fn modf(&self) -> (Self, Self) {
        let neg = self.negative;
        if self.exponent > 0 {
            return (self.clone(), Self::from_parts(neg, UBig::ZERO, 0));
        }
        let nd = self.num_digits();
        let exp = -i64::from(self.exponent);
        if exp > nd {
            return (Self::from_parts(neg, UBig::ZERO, 0), self.clone());
        }
        let (i, f) = (&self.coeff).div_rem(pow10(exp).as_ref());
        (
            Self::from_parts(neg, i, 0),
            Self::from_parts(neg, f, self.exponent),
        )
    }

    /// Removes trailing zeros from the coefficient (apd's `Decimal.Reduce`). A zero becomes a
    /// positive `0` with exponent 0.
    pub(crate) fn reduce(&self) -> Self {
        if self.form != Form::Finite {
            return self.clone();
        }
        if self.coeff.is_zero() {
            return Self::zero();
        }
        let mut d = self.clone();
        let mut nd = 0;
        if let Ok(mut i) = u128::try_from(&d.coeff) {
            const E16: u128 = 10u128.pow(16);
            while i % E16 == 0 {
                i /= E16;
                nd += 16;
            }
            if let Ok(mut j) = u64::try_from(i) {
                while j % 10 == 0 {
                    j /= 10;
                    nd += 1;
                }
                i = u128::from(j);
            } else {
                while i % 10 == 0 {
                    i /= 10;
                    nd += 1;
                }
            }
            d.coeff = UBig::from(i);
        } else {
            let ten = UBig::from(10u8);
            loop {
                let (q, r) = (&d.coeff).div_rem(&ten);
                if !r.is_zero() {
                    break;
                }
                d.coeff = q;
                nd += 1;
            }
        }
        d.exponent += nd;
        d
    }

    /// apd's `setExponent`: sets the exponent to the sum of `xs`, then applies the context's
    /// exponent limits, rounding subnormal results.
    pub(crate) fn set_exponent(
        &mut self,
        c: &Context,
        nd: Option<i64>,
        mut res: Condition,
        xs: &[i64],
    ) -> Condition {
        let mut sum = 0i64;
        for &x in xs {
            if x > i64::from(MAX_EXPONENT) {
                return Condition::SYSTEM_OVERFLOW | Condition::OVERFLOW;
            }
            if x < i64::from(MIN_EXPONENT) {
                return Condition::SYSTEM_UNDERFLOW | Condition::UNDERFLOW;
            }
            sum += x;
        }
        #[allow(clippy::cast_possible_truncation)] // a few terms within ±MAX_EXPONENT
        let mut r = sum as i32;
        let nd = nd.unwrap_or_else(|| self.num_digits());
        let adj = sum + nd - 1;
        if adj > i64::from(MAX_EXPONENT) {
            return Condition::SYSTEM_OVERFLOW | Condition::OVERFLOW;
        }
        if adj < i64::from(MIN_EXPONENT) {
            return Condition::SYSTEM_UNDERFLOW | Condition::UNDERFLOW;
        }
        #[allow(clippy::cast_possible_truncation)] // checked just above
        let v = adj as i32;
        if v < c.min_exponent {
            if !self.is_zero() {
                res |= Condition::SUBNORMAL;
            }
            let etiny = c.min_exponent - (c.precision.cast_signed() - 1);
            if r < etiny {
                let p = pow10(i64::from(etiny) - i64::from(r));
                let (mut integ, frac) = (&self.coeff).div_rem(p.as_ref());
                if !frac.is_zero() {
                    res |= Condition::INEXACT;
                    let half = (frac << 1).cmp(&p);
                    if c.rounding.should_add_one(&integ, false, half) {
                        integ += UBig::ONE;
                    }
                }
                if integ.is_zero() {
                    res |= Condition::CLAMPED;
                }
                r = etiny;
                self.coeff = integ;
                res |= Condition::ROUNDED;
            }
        } else if v > c.max_exponent {
            if self.is_zero() {
                res |= Condition::CLAMPED;
                r = c.max_exponent;
            } else {
                res |= Condition::OVERFLOW | Condition::INEXACT;
                self.form = Form::Infinite;
            }
        }
        if res.inexact() && res.intersects(Condition::SUBNORMAL) {
            res |= Condition::UNDERFLOW;
        }
        self.exponent = r;
        res
    }
}

/// The number of decimal digits of `b` (1 for zero).
pub(crate) fn num_digits(b: &UBig) -> i64 {
    if let Ok(v) = u64::try_from(b) {
        return i64::from(v.checked_ilog10().unwrap_or(0)) + 1;
    }
    if let Ok(v) = u128::try_from(b) {
        return i64::from(v.ilog10()) + 1;
    }
    // log10(2) × bits is within one of the digit count; settle it with one comparison.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let n = (b.bit_len() as f64 / std::f64::consts::LOG2_10) as i64;
    if *b >= *pow10(n) { n + 1 } else { n }
}

/// `10^n` for `n ≥ 0`; borrowed from a table for small `n`.
pub(crate) fn pow10(n: i64) -> Cow<'static, UBig> {
    static TABLE: std::sync::OnceLock<Vec<UBig>> = std::sync::OnceLock::new();
    const TABLE_SIZE: usize = 128;
    let table = TABLE.get_or_init(|| {
        let mut v = Vec::with_capacity(TABLE_SIZE);
        let mut p = UBig::ONE;
        for _ in 0..TABLE_SIZE {
            v.push(p.clone());
            p *= UBig::from(10u8);
        }
        v
    });
    let n = usize::try_from(n).unwrap_or(0);
    match table.get(n) {
        Some(p) => Cow::Borrowed(p),
        None => Cow::Owned(UBig::from(10u8).pow(n)),
    }
}

#[cfg(test)]
mod tests {
    use super::Decimal;

    #[test]
    fn int64_accepts_exact_integral_values_only() {
        for (text, want) in [
            ("-0.00", 0),
            ("1.00", 1),
            ("12E+3", 12_000),
            ("9223372036854775807.0", i64::MAX),
            ("-9223372036854775808", i64::MIN),
        ] {
            assert_eq!(text.parse::<Decimal>().expect(text).int64(), Ok(want));
        }
        for (text, why) in [
            ("-1.25", "has fractional part"),
            ("9223372036854775808", "greater than max int64"),
            ("-9223372036854775809", "less than min int64"),
        ] {
            assert_eq!(
                text.parse::<Decimal>().expect(text).int64(),
                Err(format!("{text}: {why}"))
            );
        }
    }
}
