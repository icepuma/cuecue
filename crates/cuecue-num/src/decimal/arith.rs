//! Rounding and the basic operations of apd's `Context`.
//!
//! Each operation returns the result together with the conditions it raised, or the error those
//! conditions trap under the context. The code follows apd line by line, so that results,
//! including the exponent of exact results and every rounding decision, are identical.

use super::{Decimal, Form, num_digits, pow10};
use crate::condition::{Condition, NumError, Res};
use crate::context::{Context, MAX_EXPONENT, MIN_EXPONENT, Rounding};
use dashu_int::UBig;
use dashu_int::ops::DivRem;
use std::borrow::Cow;
use std::cmp::Ordering;

/// A result with its conditions.
pub(crate) type Out = Res<(Decimal, Condition)>;

impl Context {
    pub(super) fn finish(&self, d: Decimal, res: Condition) -> Out {
        self.go_error(res).map(|c| (d, c))
    }

    /// apd's `setAsNaN`, for when `x` or `y` is a NaN.
    pub(super) fn nan_result(&self, x: &Decimal, y: Option<&Decimal>) -> Option<Out> {
        let is_nan = |d: &Decimal| matches!(d.form, Form::NaN | Form::NaNSignaling);
        if !is_nan(x) && !y.is_some_and(is_nan) {
            return None;
        }
        let nan = if x.form == Form::NaNSignaling {
            x
        } else if let Some(y) = y.filter(|y| y.form == Form::NaNSignaling) {
            y
        } else if x.form == Form::NaN {
            x
        } else {
            y?
        };
        let mut d = nan.clone();
        let mut res = Condition::NONE;
        if nan.form == Form::NaNSignaling {
            res = Condition::INVALID_OPERATION;
            d.form = Form::NaN;
        }
        Some(self.finish(d, res))
    }

    /// Rounds `x` to the context (apd's `Context.Round`).
    pub fn round(&self, x: &Decimal) -> Out {
        let mut d = x.clone();
        let res = self.round_in_place(&mut d);
        self.finish(d, res)
    }

    pub(crate) fn round_in_place(&self, d: &mut Decimal) -> Condition {
        self.rounding_round(d, true)
    }

    /// apd's `Rounder.Round`, in place.
    pub(crate) fn rounding_round(
        &self,
        d: &mut Decimal,
        disable_if_precision_zero: bool,
    ) -> Condition {
        let mut nd = num_digits(&d.coeff);
        let mut res = Condition::NONE;
        if disable_if_precision_zero && self.precision == 0 {
            let e = i64::from(d.exponent);
            return d.set_exponent(self, Some(nd), res, &[e]);
        }
        let adj = i64::from(d.exponent) + nd - 1;
        if d.sign() != 0 && adj < i64::from(self.min_exponent) {
            res |= Condition::SUBNORMAL;
            let e = i64::from(d.exponent);
            return res | d.set_exponent(self, Some(nd), res, &[e]);
        }
        let mut diff = nd - i64::from(self.precision);
        let mut known = true;
        if diff > 0 {
            if diff > i64::from(MAX_EXPONENT) {
                return Condition::SYSTEM_OVERFLOW | Condition::OVERFLOW;
            }
            res |= Condition::ROUNDED;
            let e = pow10(diff);
            let (mut y, m) = (&d.coeff).div_rem(e.as_ref());
            if !m.is_zero() {
                res |= Condition::INEXACT;
                let half = (m << 1).cmp(&e);
                if self.rounding.should_add_one(&y, d.negative, half) {
                    // apd's roundAddOne: a carry into a new digit drops the last one.
                    let before = num_digits(&y);
                    y += UBig::ONE;
                    if num_digits(&y) > before {
                        y /= UBig::from(10u8);
                        diff += 1;
                    }
                }
            }
            d.coeff = y;
            known = false;
        } else {
            diff = 0;
        }
        nd = if known { nd } else { num_digits(&d.coeff) };
        let e = i64::from(d.exponent);
        res | d.set_exponent(self, Some(nd), res, &[e, diff])
    }

    fn add_sub(&self, x: &Decimal, y: &Decimal, subtract: bool) -> Out {
        if let Some(r) = self.nan_result(x, Some(y)) {
            return r;
        }
        let xn = x.negative;
        let yn = y.negative != subtract;
        let (xi, yi) = (x.form == Form::Infinite, y.form == Form::Infinite);
        if xi || yi {
            if xi && yi && xn != yn {
                return self.finish(Decimal::nan(), Condition::INVALID_OPERATION);
            }
            let d = if xi { x.clone() } else { Decimal::infinity(yn) };
            return Ok((d, Condition::NONE));
        }
        if let Some(r) = self.add_small(x, y, xn, yn) {
            return r;
        }
        let (a, b, s) = upscale(x, y).map_err(|e| NumError::msg(format!("add: {e}")))?;
        let mut d = Decimal::from_parts(xn, UBig::ZERO, s);
        if xn == yn {
            d.coeff = a.as_ref() + b.as_ref();
        } else {
            match a.cmp(&b) {
                Ordering::Less => {
                    d.coeff = b.as_ref() - a.as_ref();
                    d.negative = !d.negative;
                }
                Ordering::Equal => d.negative = self.rounding == Rounding::Floor,
                Ordering::Greater => d.coeff = a.as_ref() - b.as_ref(),
            }
        }
        let res = self.round_in_place(&mut d);
        self.finish(d, res)
    }

    /// The common case of [`Self::add_sub`]: coefficients that fit a `u128` at the common
    /// exponent, exponents well inside the limits and a result that needs no rounding. Computes
    /// exactly what the general path does, without allocating.
    fn add_small(&self, x: &Decimal, y: &Decimal, xn: bool, yn: bool) -> Option<Out> {
        const LIMIT: i32 = MAX_EXPONENT - 80;
        if self.min_exponent != MIN_EXPONENT || self.max_exponent != MAX_EXPONENT {
            return None;
        }
        let in_range = |d: &Decimal| (-LIMIT..=LIMIT).contains(&d.exponent);
        if !in_range(x) || !in_range(y) {
            return None;
        }
        let e = x.exponent.min(y.exponent);
        let scaled = |d: &Decimal| {
            let c = u128::try_from(&d.coeff).ok()?;
            c.checked_mul(10u128.checked_pow(d.exponent.abs_diff(e))?)
        };
        let (a, b) = (scaled(x)?, scaled(y)?);
        let (neg, c) = if xn == yn {
            (xn, a.checked_add(b)?)
        } else {
            match a.cmp(&b) {
                Ordering::Less => (!xn, b - a),
                Ordering::Equal => (self.rounding == Rounding::Floor, 0),
                Ordering::Greater => (xn, a - b),
            }
        };
        if self.precision != 0 && u128_digits(c) > i64::from(self.precision) {
            return None;
        }
        Some(Ok((
            Decimal::from_parts(neg, UBig::from(c), e),
            Condition::NONE,
        )))
    }

    /// `x + y`.
    pub fn add(&self, x: &Decimal, y: &Decimal) -> Out {
        self.add_sub(x, y, false)
    }

    /// `x - y`.
    pub fn sub(&self, x: &Decimal, y: &Decimal) -> Out {
        self.add_sub(x, y, true)
    }

    /// `|x|`, rounded.
    pub(crate) fn abs(&self, x: &Decimal) -> Out {
        if let Some(r) = self.nan_result(x, None) {
            return r;
        }
        let mut d = x.abs();
        let res = self.round_in_place(&mut d);
        self.finish(d, res)
    }

    /// `x × y`.
    pub fn mul(&self, x: &Decimal, y: &Decimal) -> Out {
        if let Some(r) = self.nan_result(x, Some(y)) {
            return r;
        }
        let neg = x.negative != y.negative;
        if x.form == Form::Infinite || y.form == Form::Infinite {
            if x.is_zero() || y.is_zero() {
                return self.finish(Decimal::nan(), Condition::INVALID_OPERATION);
            }
            return Ok((Decimal::infinity(neg), Condition::NONE));
        }
        let coeff = match (u64::try_from(&x.coeff), u64::try_from(&y.coeff)) {
            (Ok(a), Ok(b)) => UBig::from(u128::from(a) * u128::from(b)),
            _ => &x.coeff * &y.coeff,
        };
        let mut d = Decimal::from_parts(neg, coeff, 0);
        let mut res = d.set_exponent(
            self,
            None,
            Condition::NONE,
            &[i64::from(x.exponent), i64::from(y.exponent)],
        );
        res |= self.round_in_place(&mut d);
        self.finish(d, res)
    }

    /// apd's `quoSpecials`: NaNs, infinities, zero divisors and a zero precision.
    fn quo_specials(&self, x: &Decimal, y: &Decimal, can_clamp: bool) -> Option<Out> {
        if let Some(r) = self.nan_result(x, Some(y)) {
            return Some(r);
        }
        let neg = x.negative != y.negative;
        let (xi, yi) = (x.form == Form::Infinite, y.form == Form::Infinite);
        if xi || yi {
            let mut res = Condition::NONE;
            let d = if xi && yi {
                res = Condition::INVALID_OPERATION;
                Decimal::nan()
            } else if xi {
                Decimal::infinity(neg)
            } else {
                let mut d = Decimal::from_parts(neg, UBig::ZERO, 0);
                if can_clamp {
                    d.exponent = self.etiny();
                    res = Condition::CLAMPED;
                }
                d
            };
            return Some(self.finish(d, res));
        }
        if y.is_zero() {
            if x.is_zero() {
                return Some(self.finish(Decimal::nan(), Condition::DIVISION_UNDEFINED));
            }
            return Some(self.finish(Decimal::infinity(neg), Condition::DIVISION_BY_ZERO));
        }
        if self.precision == 0 {
            return Some(Err(NumError::msg(
                "Context may not have 0 Precision for this operation",
            )));
        }
        None
    }

    /// `x / y`, rounded to the precision (apd's `Quo`, which pads exact results to the full
    /// precision; see [`Self::cue_quo`] for CUE's division).
    pub fn quo(&self, x: &Decimal, y: &Decimal) -> Out {
        if let Some(r) = self.quo_specials(x, y, true) {
            return r;
        }
        let neg = x.negative != y.negative;
        let shift = i64::from(x.exponent) - i64::from(y.exponent);
        let mut res = Condition::NONE;
        if x.is_zero() {
            let mut d = Decimal::from_parts(neg, UBig::ZERO, 0);
            res |= d.set_exponent(self, None, res, &[shift]);
            return self.finish(d, res);
        }
        let adj_exp10 = i64::from(self.precision) - 1;
        let (q, rem_zero, half, adj_coeffs) = quo_coeffs_small(&x.coeff, &y.coeff, adj_exp10)
            .unwrap_or_else(|| quo_coeffs(&x.coeff, &y.coeff, adj_exp10));
        let mut d = Decimal::from_parts(neg, q, 0);
        let mut nd = Some(num_digits(&d.coeff));
        if !rem_zero {
            let adj = shift - adj_coeffs - adj_exp10 + nd.unwrap_or(0) - 1;
            if adj >= i64::from(self.min_exponent) {
                res |= Condition::INEXACT | Condition::ROUNDED;
                if self.rounding.should_add_one(&d.coeff, d.negative, half) {
                    d.coeff += UBig::ONE;
                    nd = None;
                }
            }
        }
        res |= d.set_exponent(self, nd, res, &[shift, -adj_coeffs, -adj_exp10]);
        self.finish(d, res)
    }

    /// CUE's division (`internal.Context.Quo`): apd's [`Self::quo`], with an exact result reduced
    /// towards the ideal exponent of the General Decimal Arithmetic specification, so that
    /// `6.00 / 3` is `2.00` rather than 34 digits of zeros.
    pub fn cue_quo(&self, x: &Decimal, y: &Decimal) -> Out {
        let ideal = x.exponent - y.exponent;
        let (mut d, res) = self.quo(x, y)?;
        if d.form != Form::Finite || res.inexact() {
            return Ok((d, res));
        }
        let neg = d.negative;
        d = d.reduce();
        d.negative = neg;
        let mut n = i64::from(d.exponent) - i64::from(ideal);
        if self.precision != 0 {
            n = n.min(i64::from(self.precision) - d.num_digits());
        }
        if n > 0 {
            d.coeff *= pow10(n).as_ref();
            #[allow(clippy::cast_possible_truncation)] // n ≤ precision
            {
                d.exponent -= n as i32;
            }
        }
        Ok((d, res))
    }

    /// The remainder of `x / y`, with the sign of `x` (apd's `Rem`).
    pub fn rem(&self, x: &Decimal, y: &Decimal) -> Out {
        if let Some(r) = self.nan_result(x, Some(y)) {
            return r;
        }
        if x.form != Form::Finite {
            return self.finish(Decimal::nan(), Condition::INVALID_OPERATION);
        }
        if y.form == Form::Infinite {
            return Ok((x.clone(), Condition::NONE));
        }
        if y.is_zero() {
            let res = if x.is_zero() {
                Condition::DIVISION_UNDEFINED
            } else {
                Condition::INVALID_OPERATION
            };
            return self.finish(Decimal::nan(), res);
        }
        let (a, b, s) = upscale(x, y).map_err(|e| NumError::msg(format!("Rem: {e}")))?;
        let (q, r) = a.as_ref().div_rem(b.as_ref());
        if self.precision > 0 && num_digits(&q) > i64::from(self.precision) {
            return self.finish(Decimal::nan(), Condition::DIVISION_IMPOSSIBLE);
        }
        let mut d = Decimal::from_parts(x.negative, r, s);
        let res = self.round_in_place(&mut d);
        self.finish(d, res)
    }

    /// apd's unexported `quantize`: `v` rescaled to exponent `exp`, rounding as needed.
    pub(crate) fn quantize(&self, v: &Decimal, exp: i32) -> (Decimal, Condition) {
        let diff = exp - v.exponent;
        let mut d = v.clone();
        let mut res = Condition::NONE;
        if diff < 0 {
            if diff < MIN_EXPONENT {
                return (d, Condition::SYSTEM_UNDERFLOW | Condition::UNDERFLOW);
            }
            d.coeff *= pow10(-i64::from(diff)).as_ref();
        } else if diff > 0 {
            let p = d.num_digits() - i64::from(diff);
            if p < 0 {
                if !d.is_zero() {
                    // Less than a tenth of a unit in the last place is discarded.
                    d.coeff = UBig::ZERO;
                    if self
                        .rounding
                        .should_add_one(&d.coeff, d.negative, Ordering::Less)
                    {
                        d.coeff = UBig::ONE;
                    }
                    res = Condition::INEXACT | Condition::ROUNDED;
                }
            } else {
                #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
                let nc = self.with_precision(p as u32);
                d.exponent = -diff;
                res = nc.rounding_round(&mut d, false);
                if d.exponent > 0 {
                    d.coeff *= UBig::from(10u8);
                }
            }
        }
        d.exponent = exp;
        (d, res)
    }

    fn integral_specials(&self, x: &Decimal) -> Option<Out> {
        if let Some(r) = self.nan_result(x, None) {
            return Some(r);
        }
        if x.form != Form::Finite {
            return Some(Ok((x.clone(), Condition::NONE)));
        }
        None
    }

    /// `x` rounded to an integral value, without the inexact and rounded conditions.
    pub fn round_to_integral_value(&self, x: &Decimal) -> Out {
        if let Some(r) = self.integral_specials(x) {
            return r;
        }
        let (d, res) = self.quantize(x, 0);
        self.finish(d, res & !(Condition::INEXACT | Condition::ROUNDED))
    }

    /// `x` rounded to an integral value.
    pub fn round_to_integral_exact(&self, x: &Decimal) -> Out {
        if let Some(r) = self.integral_specials(x) {
            return r;
        }
        let (d, res) = self.quantize(x, 0);
        self.finish(d, res)
    }

    /// The largest integer `≤ x` (apd's `Floor`).
    pub fn floor(&self, x: &Decimal) -> Out {
        let (i, frac) = x.modf();
        if frac.sign() < 0 {
            return self.sub(&i, &Decimal::one());
        }
        Ok((i, Condition::NONE))
    }

    /// The smallest integer `≥ x` (apd's `Ceil`).
    pub fn ceil(&self, x: &Decimal) -> Out {
        let (i, frac) = x.modf();
        if frac.sign() > 0 {
            return self.add(&i, &Decimal::one());
        }
        Ok((i, Condition::NONE))
    }
}

/// The coefficient division of apd's `Quo`: the divisor and dividend are aligned to the same
/// number of digits, the dividend made the larger and then scaled by `10^adj_exp10`. Returns the
/// quotient, whether the remainder is zero, how the remainder compares with half the divisor,
/// and the digit adjustment.
fn quo_coeffs(x: &UBig, y: &UBig, adj_exp10: i64) -> (UBig, bool, Ordering, i64) {
    let mut dividend = Cow::Borrowed(x);
    let mut divisor = Cow::Borrowed(y);
    let nd_diff = num_digits(x) - num_digits(y);
    if nd_diff < 0 {
        dividend = Cow::Owned(x * pow10(-nd_diff).as_ref());
    } else if nd_diff > 0 {
        divisor = Cow::Owned(y * pow10(nd_diff).as_ref());
    }
    let mut adj_coeffs = -nd_diff;
    if dividend < divisor {
        dividend = Cow::Owned(dividend.as_ref() * UBig::from(10u8));
        adj_coeffs += 1;
    }
    let dividend = dividend.as_ref() * pow10(adj_exp10).as_ref();
    let (q, rem) = (&dividend).div_rem(divisor.as_ref());
    let half = (&rem << 1).cmp(divisor.as_ref());
    (q, rem.is_zero(), half, adj_coeffs)
}

/// [`quo_coeffs`] in `u128` arithmetic, when everything fits.
fn quo_coeffs_small(x: &UBig, y: &UBig, adj_exp10: i64) -> Option<(UBig, bool, Ordering, i64)> {
    let (x, y) = (u128::try_from(x).ok()?, u128::try_from(y).ok()?);
    let nd_diff = u128_digits(x) - u128_digits(y);
    let pow = |n: i64| 10u128.checked_pow(u32::try_from(n).ok()?);
    let (mut dividend, mut divisor) = (x, y);
    if nd_diff < 0 {
        dividend = dividend.checked_mul(pow(-nd_diff)?)?;
    } else if nd_diff > 0 {
        divisor = divisor.checked_mul(pow(nd_diff)?)?;
    }
    let mut adj_coeffs = -nd_diff;
    if dividend < divisor {
        dividend = dividend.checked_mul(10)?;
        adj_coeffs += 1;
    }
    let dividend = dividend.checked_mul(pow(adj_exp10)?)?;
    let (q, rem) = match (u64::try_from(dividend), u64::try_from(divisor)) {
        (Ok(a), Ok(b)) => (u128::from(a / b), u128::from(a % b)),
        _ => (dividend / divisor, dividend % divisor),
    };
    // 2·rem vs divisor, without overflowing.
    let half = rem.cmp(&(divisor - rem));
    Some((UBig::from(q), rem == 0, half, adj_coeffs))
}

/// The number of decimal digits of `v` (1 for zero).
fn u128_digits(v: u128) -> i64 {
    i64::from(v.checked_ilog10().unwrap_or(0)) + 1
}

/// apd's `upscale`: both coefficients at the smaller exponent.
fn upscale<'a>(a: &'a Decimal, b: &'a Decimal) -> Res<(Cow<'a, UBig>, Cow<'a, UBig>, i32)> {
    if a.exponent == b.exponent {
        return Ok((Cow::Borrowed(&a.coeff), Cow::Borrowed(&b.coeff), a.exponent));
    }
    let (hi, lo, swapped) = if a.exponent < b.exponent {
        (b, a, true)
    } else {
        (a, b, false)
    };
    let s = i64::from(hi.exponent) - i64::from(lo.exponent);
    if s > i64::from(MAX_EXPONENT) {
        return Err(NumError::ExponentOutOfRange);
    }
    let x = Cow::Owned(&hi.coeff * pow10(s).as_ref());
    let y = Cow::Borrowed(&lo.coeff);
    Ok(if swapped {
        (y, x, lo.exponent)
    } else {
        (x, y, lo.exponent)
    })
}
