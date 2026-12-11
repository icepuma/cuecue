//! Parsing decimal strings (apd's `SetString`).

use super::{Decimal, Form};
use crate::condition::{Condition, NumError};
use crate::context::Context;
use dashu_int::UBig;
use std::str::FromStr;

impl Decimal {
    /// apd's unexported `setString`. On an exponent error the coefficient is still set, which
    /// CUE's literal parsing relies on to accept a zero with any exponent.
    pub(crate) fn set_string(c: &Context, orig: &str) -> (Self, Result<Condition, NumError>) {
        let mut d = Self {
            form: Form::NaN,
            ..Self::default()
        };
        let (s, neg) = match orig.strip_prefix('-') {
            Some(s) => (s, true),
            None => (orig.strip_prefix('+').unwrap_or(orig), false),
        };
        d.negative = neg;
        // apd lowercases the string; compare case-insensitively instead of allocating.
        let lower;
        let s = if s.bytes().any(|b| b.is_ascii_uppercase() && b != b'E') {
            lower = s.to_ascii_lowercase();
            lower.as_str()
        } else {
            s
        };
        if s.starts_with(['-', '+']) {
            return (d, Err(NumError::msg(format!("could not parse: {orig}"))));
        }
        if s == "infinity" || s == "inf" {
            d.form = Form::Infinite;
            return (d, Ok(Condition::NONE));
        }
        let (s, nan) = match s.strip_prefix("nan") {
            Some(rest) => (rest, true),
            None => (s, false),
        };
        let (s, nan) = match s.strip_prefix("snan") {
            Some(rest) => {
                d.form = Form::NaNSignaling;
                (rest, true)
            }
            None => (s, nan),
        };
        if nan {
            if !s.is_empty() && s.parse::<u64>().is_err() {
                return (
                    d,
                    Err(NumError::msg(format!("parse payload: {s}: invalid syntax"))),
                );
            }
            return (d, Ok(Condition::NONE));
        }
        let mut exps = [0i64; 2];
        let mut n = 0;
        let mut mant = s;
        if let Some(i) = mant.find(['e', 'E']) {
            let Ok(e) = mant[i + 1..].parse::<i32>() else {
                let e = &mant[i + 1..];
                return (
                    d,
                    Err(NumError::msg(format!(
                        "parse exponent: {e}: invalid syntax"
                    ))),
                );
            };
            exps[n] = i64::from(e);
            n += 1;
            mant = &mant[..i];
        }
        let (int, frac) = match mant.find('.') {
            Some(i) => {
                exps[n] = -i64::try_from(mant.len() - i - 1).unwrap_or(i64::MAX);
                n += 1;
                (&mant[..i], &mant[i + 1..])
            }
            None => (mant, ""),
        };
        if int.len() + frac.len() == 0
            || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
        {
            return (
                d,
                Err(NumError::msg(format!("parse mantissa: {int}{frac}"))),
            );
        }
        d.coeff = parse_digits(int, frac);
        d.form = Form::Finite;
        let res = d.set_exponent(c, None, Condition::NONE, &exps[..n]);
        let r = c.go_error(res);
        (d, r)
    }

    /// Parses `s` and rounds it to the context (apd's `Context.SetString`).
    pub fn parse_with(c: &Context, s: &str) -> Result<(Self, Condition), NumError> {
        let (mut d, r) = Self::set_string(c, s);
        let mut res = r?;
        res |= c.round_in_place(&mut d);
        c.go_error(res).map(|res| (d, res))
    }
}

/// Parses the ASCII digits of `a` followed by those of `b`, without allocating for up to 38.
pub(crate) fn parse_digits(a: &str, b: &str) -> UBig {
    let digits = a.bytes().chain(b.bytes());
    match a.len() + b.len() {
        0..=19 => UBig::from(digits.fold(0u64, |v, c| v * 10 + u64::from(c - b'0'))),
        20..=38 => UBig::from(digits.fold(0u128, |v, c| v * 10 + u128::from(c - b'0'))),
        _ => UBig::from_str_radix(&[a, b].concat(), 10).unwrap_or_default(),
    }
}

impl FromStr for Decimal {
    type Err = NumError;

    /// Parses an exact decimal such as `-1.25e+3`, `Infinity` or `NaN`, without rounding
    /// (apd's `Decimal.SetString`).
    fn from_str(s: &str) -> Result<Self, NumError> {
        Self::parse_with(&Context::APD_BASE, s).map(|(d, _)| d)
    }
}
