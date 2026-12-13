//! Binary scaling and round-to-nearest-even from Go's `math/big`.
use dashu_int::{UBig, ops::BitTest as _};
use std::cmp::Ordering;

/// `m × 2^e`; `m` is normalised to exactly `prec` bits by `round`.
#[derive(Clone, Debug)]
pub struct BigFloat {
    pub m: UBig,
    pub e: i64,
}

fn bits(m: &UBig) -> i64 {
    i64::try_from(m.bit_len()).unwrap_or(i64::MAX)
}

/// Go's `setExpAndRound` with `ToNearestEven`: rounds `m × 2^e` (plus a sticky bit for
/// discarded nonzero bits) to `prec` bits.
fn round(m: UBig, e: i64, sticky: bool, prec: i64) -> BigFloat {
    let shift = bits(&m) - prec;
    if shift <= 0 {
        let s = usize::try_from(-shift).unwrap_or(0);
        return BigFloat {
            m: m << s,
            e: e + shift,
        };
    }
    let s = usize::try_from(shift).unwrap_or(0);
    let half = m.bit(s - 1);
    let below = sticky || (s > 1 && m.trailing_zeros().is_some_and(|z| z < s - 1));
    let mut q = m >> s;
    let mut e = e + shift;
    if half && (below || q.bit(0)) {
        q += UBig::ONE;
        if bits(&q) > prec {
            q >>= 1;
            e += 1;
        }
    }
    BigFloat { m: q, e }
}

fn mul(x: &BigFloat, y: &BigFloat, prec: i64) -> BigFloat {
    round(&x.m * &y.m, x.e + y.e, false, prec)
}

/// Go's `uquo`: correctly rounded via a sticky bit from the remainder.
fn quo(num: &BigFloat, den: &BigFloat, prec: i64) -> BigFloat {
    let shift = (prec + 2 + bits(&den.m) - bits(&num.m)).max(0);
    let scaled = &num.m << usize::try_from(shift).unwrap_or(0);
    let (quot, rem) = (&scaled / &den.m, &scaled % &den.m);
    round(quot, num.e - den.e - shift, rem != UBig::ZERO, prec)
}

/// Go's `Float.pow5` uses an extra word of precision for the base.
fn pow5(mut n: u64, prec: i64) -> BigFloat {
    const M: u64 = 27;
    let exact = |k: u64| {
        round(
            UBig::from(5u64.pow(u32::try_from(k).unwrap_or(0))),
            0,
            false,
            prec,
        )
    };
    if n <= M {
        return exact(n);
    }
    let mut z = exact(M);
    n -= M;
    let mut f = round(UBig::from(5u8), 0, false, prec + 64);
    while n > 0 {
        if n & 1 != 0 {
            z = mul(&z, &f, prec);
        }
        f = mul(&f, &f, prec + 64);
        n >>= 1;
    }
    z
}

impl BigFloat {
    /// Magnitude of a finite decimal, rounded to the nearest even significand.
    /// A precision of zero selects the 64-bit default of Go's `big.Float.Parse`.
    pub fn from_decimal_abs(d: &crate::Decimal, precision: u32) -> Option<Self> {
        if !d.is_finite() {
            return None;
        }
        if d.is_zero() {
            return Some(Self {
                m: UBig::ZERO,
                e: 0,
            });
        }
        let bits = if precision == 0 { 64 } else { precision };
        Some(Self::scaled(d.coeff.clone(), d.exponent, false, bits))
    }

    /// Round a nonnegative rational with an unbounded binary exponent.
    pub fn ratio(n: UBig, d: UBig, precision: u32) -> Option<Self> {
        (d != UBig::ZERO).then(|| {
            quo(
                &Self { m: n, e: 0 },
                &Self { m: d, e: 0 },
                i64::from(precision),
            )
        })
    }

    /// Round a nonnegative rational to an IEEE binary32 or binary64 value.
    /// Return None for overflow, a zero denominator, or an unknown width.
    pub fn ieee_ratio(n: UBig, d: UBig, width: u32) -> Option<Self> {
        let (precision, minimum, maximum) = match width {
            32 => (24_i64, -149_i64, 127_i64),
            64 => (53, -1074, 1023),
            _ => return None,
        };
        if d == UBig::ZERO {
            return None;
        }
        let num = Self { m: n, e: 0 };
        let den = Self { m: d, e: 0 };
        // One guard bit plus the sticky remainder distinguish exact ties.
        // Subnormals use the fixed spacing 2^minimum, without first
        // rounding to the normal significand precision.
        let shift = precision + 2 + bits(&den.m) - bits(&num.m);
        if shift > -minimum {
            let scaled = &num.m << usize::try_from(1 - minimum).ok()?;
            let q = &scaled / &den.m;
            if bits(&q) <= precision {
                let odd = q.bit(1);
                let up = q.bit(0) && (odd || &scaled % &den.m != UBig::ZERO);
                let mut m = q >> 1;
                if up {
                    m += UBig::ONE;
                }
                return Some(Self { m, e: minimum });
            }
        }
        let value = quo(&num, &den, precision);
        (value.e + precision - 1 <= maximum).then_some(value)
    }

    /// Round a positive coefficient multiplied by 10^exp (or 2^exp for hex).
    /// Go adds one word of working precision for powers of five.
    pub fn scaled(coeff: UBig, exp: i32, hex: bool, precision: u32) -> Self {
        let prec = i64::from(precision);
        let e = i64::from(exp);
        let scaled = Self { m: coeff, e };
        match (hex, e.cmp(&0)) {
            (true, _) | (_, Ordering::Equal) => round(scaled.m, e, false, prec),
            (_, Ordering::Greater) => mul(&scaled, &pow5(e.unsigned_abs(), prec + 64), prec),
            (_, Ordering::Less) => quo(&scaled, &pow5(e.unsigned_abs(), prec + 64), prec),
        }
    }
}
