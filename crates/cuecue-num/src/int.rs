//! Arbitrary-precision integers with an inline `i64` fast path.

use crate::condition::NumError;
use dashu_int::ops::{DivEuclid, DivRem, DivRemAssign, RemEuclid, UnsignedAbs};
use dashu_int::{IBig, Sign, UBig};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

/// An integer of any size. Values that fit an `i64` are stored inline and use machine
/// arithmetic; an overflow promotes to a heap-allocated big integer, and results that fit an
/// `i64` again are demoted, so equal values always have the same representation.
#[derive(Clone)]
pub struct Int(Repr);

#[derive(Clone)]
enum Repr {
    Small(i64),
    /// Never fits an `i64`.
    Big(Box<IBig>),
}

impl Int {
    pub const ZERO: Self = Self(Repr::Small(0));

    fn from_ibig(v: IBig) -> Self {
        match i64::try_from(&v) {
            Ok(i) => Self(Repr::Small(i)),
            Err(_) => Self(Repr::Big(Box::new(v))),
        }
    }

    pub(crate) fn from_sign_mag(negative: bool, mag: UBig) -> Self {
        let sign = if negative {
            Sign::Negative
        } else {
            Sign::Positive
        };
        Self::from_ibig(IBig::from_parts(sign, mag))
    }

    /// Sign and magnitude.
    pub(crate) fn to_sign_mag(&self) -> (bool, UBig) {
        match &self.0 {
            Repr::Small(i) => (*i < 0, UBig::from(i.unsigned_abs())),
            Repr::Big(b) => (b.sign() == Sign::Negative, (**b).clone().unsigned_abs()),
        }
    }

    fn to_ibig(&self) -> IBig {
        match &self.0 {
            Repr::Small(i) => IBig::from(*i),
            Repr::Big(b) => (**b).clone(),
        }
    }

    /// The value as an `i64`, if it fits.
    pub fn to_i64(&self) -> Option<i64> {
        match self.0 {
            Repr::Small(i) => Some(i),
            Repr::Big(_) => None,
        }
    }

    /// The value as a `u64`, if it fits.
    pub fn to_u64(&self) -> Option<u64> {
        match &self.0 {
            Repr::Small(i) => u64::try_from(*i).ok(),
            Repr::Big(b) => u64::try_from(b.as_ref()).ok(),
        }
    }

    pub fn is_zero(&self) -> bool {
        matches!(self.0, Repr::Small(0))
    }

    pub fn is_negative(&self) -> bool {
        match &self.0 {
            Repr::Small(i) => *i < 0,
            Repr::Big(b) => b.sign() == Sign::Negative,
        }
    }

    /// Parses digits in `radix` (2 to 36) with an optional leading `-`.
    pub fn from_str_radix(s: &str, radix: u32) -> Result<Self, NumError> {
        if radix == 10
            && s.len() <= 18
            && let Ok(i) = s.parse::<i64>()
        {
            return Ok(Self(Repr::Small(i)));
        }
        IBig::from_str_radix(s, radix)
            .map(Self::from_ibig)
            .map_err(|e| NumError::msg(format!("invalid integer {s:?}: {e}")))
    }

    /// Appends the signed digits in bases 2 through 62, as in Go's `big.Int.Append`.
    /// Digits 10 through 35 are lowercase and 36 through 61 are uppercase.
    pub fn append_radix(&self, out: &mut Vec<u8>, base: u32) -> Result<(), NumError> {
        use std::io::Write;

        const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let base = u8::try_from(base)
            .ok()
            .filter(|b| (2..=62).contains(b))
            .ok_or_else(|| NumError::msg("invalid base"))?;
        if base <= 36 {
            return match &self.0 {
                Repr::Small(i) => write!(out, "{}", IBig::from(*i).in_radix(base)),
                Repr::Big(b) => write!(out, "{}", b.in_radix(base)),
            }
            .map_err(|e| NumError::msg(e.to_string()));
        }

        // Dashu stops at base 36. Extract a machine word of digits per division.
        let (negative, mut magnitude) = self.to_sign_mag();
        if negative {
            out.push(b'-');
        }
        let start = out.len();
        let base = usize::from(base);
        let width = usize::MAX.ilog(base);
        let divisor = base.pow(width);
        loop {
            let mut chunk = magnitude.div_rem_assign(divisor);
            for _ in 0..width {
                out.push(DIGITS[chunk % base]);
                chunk /= base;
                if chunk == 0 && magnitude.is_zero() {
                    out[start..].reverse();
                    return Ok(());
                }
            }
        }
    }

    #[must_use]
    pub fn add(&self, y: &Self) -> Self {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let Some(r) = a.checked_add(*b)
        {
            return Self(Repr::Small(r));
        }
        Self::from_ibig(self.to_ibig() + y.to_ibig())
    }

    #[must_use]
    pub fn sub(&self, y: &Self) -> Self {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let Some(r) = a.checked_sub(*b)
        {
            return Self(Repr::Small(r));
        }
        Self::from_ibig(self.to_ibig() - y.to_ibig())
    }

    #[must_use]
    pub fn mul(&self, y: &Self) -> Self {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let Some(r) = a.checked_mul(*b)
        {
            return Self(Repr::Small(r));
        }
        Self::from_ibig(self.to_ibig() * y.to_ibig())
    }

    #[must_use]
    pub fn neg(&self) -> Self {
        match self.0 {
            Repr::Small(i) if i != i64::MIN => Self(Repr::Small(-i)),
            _ => Self::from_ibig(-self.to_ibig()),
        }
    }

    fn nonzero(y: &Self) -> Result<(), NumError> {
        if y.is_zero() {
            Err(NumError::msg("division by zero"))
        } else {
            Ok(())
        }
    }

    /// Euclidean division: the quotient of CUE's `div`, so that `mod` is never negative.
    pub fn div(&self, y: &Self) -> Result<Self, NumError> {
        Self::nonzero(y)?;
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let Some(r) = a.checked_div_euclid(*b)
        {
            return Ok(Self(Repr::Small(r)));
        }
        Ok(Self::from_ibig(self.to_ibig().div_euclid(y.to_ibig())))
    }

    /// Euclidean modulus (CUE's `mod`): `0 ≤ mod < |y|`.
    pub fn modulo(&self, y: &Self) -> Result<Self, NumError> {
        Self::nonzero(y)?;
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let Some(r) = a.checked_rem_euclid(*b)
        {
            return Ok(Self(Repr::Small(r)));
        }
        Ok(Self::from_ibig(IBig::from(
            self.to_ibig().rem_euclid(y.to_ibig()),
        )))
    }

    /// Truncated division (CUE's `quo`).
    pub fn quo(&self, y: &Self) -> Result<Self, NumError> {
        Self::nonzero(y)?;
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let Some(r) = a.checked_div(*b)
        {
            return Ok(Self(Repr::Small(r)));
        }
        Ok(Self::from_ibig(self.to_ibig() / y.to_ibig()))
    }

    /// Truncated remainder (CUE's `rem`), with the sign of `self`.
    pub fn rem(&self, y: &Self) -> Result<Self, NumError> {
        Self::nonzero(y)?;
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let Some(r) = a.checked_rem(*b)
        {
            return Ok(Self(Repr::Small(r)));
        }
        Ok(Self::from_ibig(self.to_ibig() % y.to_ibig()))
    }

    /// Truncated quotient and remainder.
    pub(crate) fn quo_rem(&self, y: &Self) -> Result<(Self, Self), NumError> {
        Self::nonzero(y)?;
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &y.0)
            && let (Some(q), Some(r)) = (a.checked_div(*b), a.checked_rem(*b))
        {
            return Ok((Self(Repr::Small(q)), Self(Repr::Small(r))));
        }
        let (q, r) = self.to_ibig().div_rem(y.to_ibig());
        Ok((Self::from_ibig(q), Self::from_ibig(r)))
    }
}

impl From<i64> for Int {
    fn from(i: i64) -> Self {
        Self(Repr::Small(i))
    }
}

impl From<i32> for Int {
    fn from(i: i32) -> Self {
        Self(Repr::Small(i.into()))
    }
}

impl From<u64> for Int {
    fn from(u: u64) -> Self {
        match i64::try_from(u) {
            Ok(i) => Self(Repr::Small(i)),
            Err(_) => Self(Repr::Big(Box::new(IBig::from(u)))),
        }
    }
}

impl PartialEq for Int {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Int {}

impl PartialOrd for Int {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Int {
    fn cmp(&self, other: &Self) -> Ordering {
        match (&self.0, &other.0) {
            (Repr::Small(a), Repr::Small(b)) => a.cmp(b),
            (Repr::Big(a), Repr::Big(b)) => a.cmp(b),
            // A big value is beyond every small one.
            (Repr::Big(a), Repr::Small(_)) => {
                if a.sign() == Sign::Negative {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (Repr::Small(_), Repr::Big(b)) => {
                if b.sign() == Sign::Negative {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
        }
    }
}

impl Hash for Int {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.0 {
            Repr::Small(i) => i.hash(state),
            Repr::Big(b) => b.hash(state),
        }
    }
}

impl fmt::Display for Int {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Repr::Small(i) => i.fmt(f),
            Repr::Big(b) => b.fmt(f),
        }
    }
}

impl fmt::Debug for Int {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(s: &str) -> Int {
        Int::from_str_radix(s, 10).unwrap_or(Int::ZERO)
    }

    #[test]
    fn append_radix_preserves_prefix_and_digit_case() -> Result<(), NumError> {
        for base in 2..=62_u32 {
            let mut out = b"prefix".to_vec();
            Int::from(i64::from(base)).append_radix(&mut out, base)?;
            assert_eq!(out, b"prefix10");
        }
        for (number, base, expected) in [
            ("0", 62, "0"),
            ("-9223372036854775808", 16, "-8000000000000000"),
            ("18446744073709551616", 16, "10000000000000000"),
            ("35", 36, "z"),
            ("36", 37, "A"),
            (
                "-704423425546998022968330264616372469",
                62,
                "-1000000000000000000AZ",
            ),
        ] {
            let mut out = vec![0xff];
            Int::from_str_radix(number, 10)?.append_radix(&mut out, base)?;
            assert_eq!(out[0], 0xff);
            assert_eq!(&out[1..], expected.as_bytes());
        }
        Ok(())
    }

    #[test]
    fn invalid_base_leaves_output_intact() {
        let mut out = b"prefix".to_vec();
        for base in [0, 1, 63, 258, u32::MAX] {
            assert_eq!(
                Int::ZERO.append_radix(&mut out, base),
                Err(NumError::msg("invalid base"))
            );
            assert_eq!(out, b"prefix");
        }
    }

    #[test]
    fn promotes_and_demotes() {
        let max = Int::from(i64::MAX);
        let big = max.add(&Int::from(1));
        assert!(big.to_i64().is_none());
        assert_eq!(big.to_string(), "9223372036854775808");
        assert_eq!(big.sub(&Int::from(1)).to_i64(), Some(i64::MAX));
        assert_eq!(Int::from(i64::MIN).neg().to_string(), "9223372036854775808");
        assert_eq!(int("-9223372036854775808").to_i64(), Some(i64::MIN));
    }

    #[test]
    fn unsigned_conversion_checks_both_limits() {
        for n in [0, 1, (1 << 63) - 1, 1 << 63, u64::MAX] {
            assert_eq!(Int::from(n).to_u64(), Some(n));
        }
        assert_eq!(Int::from(-1).to_u64(), None);
        assert_eq!(Int::from(u64::MAX).neg().to_u64(), None);
        assert_eq!(Int::from(u64::MAX).add(&Int::from(1)).to_u64(), None);
        assert_eq!(int("18446744073709551615").to_u64(), Some(u64::MAX));
        assert_eq!(
            Int::from_str_radix("ffffffffffffffff", 16)
                .ok()
                .and_then(|n| n.to_u64()),
            Some(u64::MAX)
        );
    }

    #[test]
    fn division_kinds() {
        let r = |a: i64, b: i64| {
            let (a, b) = (Int::from(a), Int::from(b));
            [a.div(&b), a.modulo(&b), a.quo(&b), a.rem(&b)]
                .map(|r| r.ok().and_then(|v| v.to_i64()).unwrap_or(i64::MAX))
        };
        assert_eq!(r(7, -2), [-3, 1, -3, 1]);
        assert_eq!(r(-7, 2), [-4, 1, -3, -1]);
        assert_eq!(r(-7, -2), [4, 1, 3, -1]);
        assert!(Int::from(1).div(&Int::ZERO).is_err());
        // i64::MIN / -1 overflows the fast path.
        assert_eq!(
            Int::from(i64::MIN)
                .quo(&Int::from(-1))
                .map(|v| v.to_string())
                .ok(),
            Some("9223372036854775808".into())
        );
    }
}
