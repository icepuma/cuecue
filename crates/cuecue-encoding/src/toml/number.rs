//! Numbers as Go CUE's `Value.Decode` hands them to go-toml: `int64` or `*big.Int`, `float64`
//! or `*big.Float`. The big types encode as their `MarshalText`. A `*big.Float` comes from
//! `Value.Float`, which parses the decimal's text with `big.Float.Parse` at precision 64; its
//! text is `Text('g', -1)`. Both steps are ported from Go's `math/big` (floatconv.go, ftoa.go,
//! decimal.go) so the digits agree, including Go's rounding of `5**n` to 128 bits.

use cuecue_num::{binary::BigFloat, parse_literal};
use dashu_int::UBig;
use dashu_int::ops::BitTest as _;
use std::cmp::Ordering;
use std::fmt::Write as _;

/// `Value.Int64`, or the `big.Int` text for ints beyond int64.
pub(super) fn int(t: &str) -> Result<i64, String> {
    let Some(i) = parse_literal(t).ok().and_then(|n| n.to_int()) else {
        return Err(t.to_owned());
    };
    i.to_i64().ok_or_else(|| i.to_string())
}

/// `Value.Float64`, or the `big.Float` text for values beyond float64's range.
pub(super) fn float(t: &str) -> Result<f64, String> {
    let Some(d) = parse_literal(t).ok().map(cuecue_num::Num::into_value) else {
        return Err(t.to_owned());
    };
    if d.is_zero() {
        return Ok(0.0);
    }
    // Go's `initFloat64Bounds`: 40-digit decimals, compared exactly.
    let bound = |s: &str| parse_literal(s).map(cuecue_num::Num::into_value);
    let (Ok(small), Ok(max)) = (
        bound("4.940656458412465441765687928682213723651e-324"),
        bound("1.797693134862315708145274237317043567981e+308"),
    ) else {
        return Err(t.to_owned());
    };
    let a = d.abs();
    let text = d.to_string();
    if a.compare(&small) == Ordering::Less || a.compare(&max) == Ordering::Greater {
        return Err(big_float_text(&text).unwrap_or(text));
    }
    text.parse().map_err(|_| text)
}

/// `new(big.Float).Parse(text, 0)` (precision 64) followed by `Text('g', -1)`, for nonzero
/// values beyond float64 (always `%e` form).
fn big_float_text(text: &str) -> Option<String> {
    let (neg, t) = text.strip_prefix('-').map_or((false, text), |r| (true, r));
    let (mant, exp) = t.split_once(['e', 'E']).unwrap_or((t, "0"));
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let exp10 = exp.parse::<i64>().ok()? - i64::try_from(frac.len()).ok()?;
    let coeff = UBig::from_str_radix(&format!("{int}{frac}"), 10).ok()?;
    if coeff == UBig::ZERO {
        return None;
    }
    let value = BigFloat::scaled(coeff, i32::try_from(exp10).ok()?, false, 64);
    let (digits, dexp) = shortest(&value);
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    // Go's `fmtE` with the shortest precision.
    out.push_str(&digits[..1]);
    if digits.len() > 1 {
        out.push('.');
        out.push_str(&digits[1..]);
    }
    let e = dexp - 1;
    let _ = write!(out, "e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    Some(out)
}

/// Go's `decimal.init`: the exact decimal digits of `m × 2^e` (trailing zeros trimmed) and the
/// exponent `exp` with value `0.digits × 10^exp`.
fn decimal(m: &UBig, e: i64) -> (Vec<u8>, i64) {
    let (n, shift) = if e >= 0 {
        (m << usize::try_from(e).unwrap_or(0), 0)
    } else {
        let k = usize::try_from(-e).unwrap_or(0);
        (m * UBig::from(5u8).pow(k), -e)
    };
    let s = n.to_string().into_bytes();
    let exp = i64::try_from(s.len()).unwrap_or(0) - shift;
    let end = s.iter().rposition(|&c| c != b'0').map_or(0, |i| i + 1);
    (s[..end].to_vec(), exp)
}

/// Go's `roundShortest` for a 64-bit float: the fewest digits that parse back to `x`.
fn shortest(value: &BigFloat) -> (String, i64) {
    let (mut d, mut exp) = decimal(&value.m, value.e);
    // value = mant × 2^half with the lsb of mant at 1/2 ulp.
    let mant = &value.m << 1;
    let half = value.e - 1;
    let (lower, _) = decimal(&(&mant - UBig::ONE), half);
    let (upper, _) = decimal(&(&mant + UBig::ONE), half);
    let inclusive = !value.m.bit(0);
    let at = |v: &[u8], i: usize| v.get(i).copied().unwrap_or(b'0');
    for i in 0..d.len() {
        let (lo, mid, hi) = (at(&lower, i), d[i], at(&upper, i));
        let okdown = lo != mid || inclusive && i + 1 == lower.len();
        let okup = mid != hi && (inclusive || mid + 1 < hi || i + 1 < upper.len());
        let up = match (okdown, okup) {
            (true, true) => should_round_up(&d, i + 1),
            (true, false) => false,
            (false, true) => true,
            (false, false) => continue,
        };
        d.truncate(i + 1);
        if up {
            round_up(&mut d, &mut exp);
        }
        let end = d.iter().rposition(|&c| c != b'0').map_or(0, |i| i + 1);
        d.truncate(end);
        break;
    }
    (String::from_utf8(d).unwrap_or_default(), exp)
}

/// Go's `shouldRoundUp` (round half to even on the digit before `n`).
fn should_round_up(d: &[u8], n: usize) -> bool {
    if d[n] == b'5' && n + 1 == d.len() {
        return n > 0 && (d[n - 1] - b'0') & 1 != 0;
    }
    d[n] >= b'5'
}

/// Go's `decimal.roundUp` on already truncated digits.
fn round_up(d: &mut Vec<u8>, exp: &mut i64) {
    while let Some(&c) = d.last() {
        if c < b'9' {
            *d.last_mut().unwrap_or(&mut 0) += 1;
            return;
        }
        d.pop();
    }
    d.push(b'1');
    *exp += 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_go() {
        // Values from `cue export --out toml` (cue v0.18.0).
        for (t, want) in [
            ("1e400", "1e+400"),
            ("-1.5e-400", "-1.5e-400"),
            ("1.7976931348623157e309", "1.7976931348623157e+309"),
            (
                "123456789012345678901234567890e400",
                "1.234567890123456789e+429",
            ),
            (
                "3.3333333333333333333333333333e-330",
                "3.3333333333333333334e-330",
            ),
            ("7e-325", "7e-325"),
            ("2.4703282292062327e-324", "2.4703282292062327e-324"),
            ("9.999999999999999999999999e99999", "1e+100000"),
            ("1e-324", "1e-324"),
            ("2.5e-324", "2.5e-324"),
            (
                "1.797693134862315708145274237317043567982e+308",
                "1.7976931348623157081e+308",
            ),
        ] {
            assert_eq!(float(t), Err(want.to_owned()), "{t}");
        }
        assert_eq!(float("1.5"), Ok(1.5));
        assert_eq!(float("0e999"), Ok(0.0));
        assert_eq!(
            int("0x10000000000000000"),
            Err("18446744073709551616".to_owned())
        );
        assert_eq!(int("1_000"), Ok(1000));
    }
}
