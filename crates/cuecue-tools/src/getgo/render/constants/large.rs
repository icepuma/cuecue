//! Go's go/constant switches from a reduced fraction to a 512-bit float
//! when either component reaches 4096 bits. Later operations stay binary.
use super::{IBig, Number, Token};
use cuecue_num::binary::BigFloat;
use dashu_int::ops::{BitTest, Gcd, UnsignedAbs};
use std::cmp::Ordering;

pub(super) const MAX_EXP: i64 = 4096;
const PREC: u32 = 512;

impl Number {
    pub(super) fn from_float(mut f: BigFloat, negative: bool) -> Option<Self> {
        let exponent = f.e + i64::from(PREC);
        if f.m.is_zero() || exponent < i64::from(i32::MIN) {
            f.m = dashu_int::UBig::ZERO;
            f.e = 0;
        } else if exponent > i64::from(i32::MAX) {
            return None;
        }
        let n = IBig::from(f.m);
        Some(Self {
            n: if negative { -n } else { n },
            d: IBig::ONE,
            float: true,
            binary_exp: Some(f.e),
        })
    }

    /// Go's makeRat tests the sizes *after* reduction.
    pub(super) fn reduce(mut self) -> Option<Self> {
        let small = |x: &IBig| x.bit_len() < 4096;
        if !self.float || (small(&self.n) && small(&self.d)) {
            return Some(self);
        }
        let gcd = IBig::from((&self.n).gcd(&self.d));
        self.n /= &gcd;
        self.d /= gcd;
        if small(&self.n) && small(&self.d) {
            return Some(self);
        }
        self.promote()
    }

    pub(super) fn promote(self) -> Option<Self> {
        if self.binary_exp.is_some() {
            return Some(self);
        }
        let negative = (self.n < IBig::ZERO) != (self.d < IBig::ZERO);
        Self::from_float(
            BigFloat::ratio(self.n.unsigned_abs(), self.d.unsigned_abs(), PREC)?,
            negative,
        )
    }

    pub(super) fn float_op(self, op: Token, other: Self) -> Option<Self> {
        let a = self.promote()?;
        let mut b = other.promote()?;
        let (x, y) = (a.binary_exp?, b.binary_exp?);
        let (n, d, exp) = match op {
            Token::Add | Token::Sub => {
                if op == Token::Sub {
                    b.n = -b.n;
                }
                // Outside the guard bit even subtraction at a power of
                // two rounds to the larger operand. Never shift by an
                // arbitrarily large difference between exponents.
                if a.n == IBig::ZERO || (b.n != IBig::ZERO && y - x > i64::from(PREC) + 1) {
                    return Some(b);
                }
                if b.n == IBig::ZERO || x - y > i64::from(PREC) + 1 {
                    return Some(a);
                }
                let exp = x.min(y);
                let sum = (a.n << usize::try_from(x - exp).ok()?)
                    + (b.n << usize::try_from(y - exp).ok()?);
                (sum, IBig::ONE, exp)
            }
            Token::Mul => (a.n * b.n, IBig::ONE, x + y),
            Token::Quo => (a.n, b.n, x - y),
            _ => return None,
        };
        let negative = (n < IBig::ZERO) != (d < IBig::ZERO);
        let mut f = BigFloat::ratio(n.unsigned_abs(), d.unsigned_abs(), PREC)?;
        f.e += exp;
        Self::from_float(f, negative)
    }

    pub(super) fn float_cmp(&self, other: &Self) -> Ordering {
        let a = self.clone().promote().expect("finite operand");
        let b = other.clone().promote().expect("finite operand");
        let sign = a.n.cmp(&IBig::ZERO);
        if sign == Ordering::Equal || sign != b.n.cmp(&IBig::ZERO) {
            return a.n.cmp(&b.n);
        }
        let order = a.binary_exp.cmp(&b.binary_exp);
        let order = if sign.is_lt() { order.reverse() } else { order };
        order.then_with(|| a.n.cmp(&b.n))
    }

    pub(super) fn float_integer(self) -> Option<IBig> {
        if (self.binary_exp? + i64::from(PREC)).abs() >= MAX_EXP {
            return None;
        }
        let exact = self.into_fraction();
        if let Some(n) = exact.clone().into_integer() {
            return Some(n);
        }
        // go/constant.ToInt tolerates rounding errors from prior
        // operations. Retry at four fewer bits, first toward zero,
        // then away from zero.
        let mut step = IBig::from(16);
        let remainder = &exact.n % &step;
        if remainder == IBig::ZERO {
            return None;
        }
        if exact.n < IBig::ZERO {
            step = -step;
        }
        let mut rounded = exact;
        rounded.n -= remainder;
        if let Some(n) = rounded.clone().into_integer() {
            return Some(n);
        }
        rounded.n += step;
        rounded.into_integer()
    }

    /// Materialize a fraction for output or a range-checked conversion.
    pub(super) fn into_fraction(mut self) -> Self {
        if let Some(exp) = self.binary_exp.take() {
            let shift = usize::try_from(exp.unsigned_abs()).expect("Go float exponent");
            if exp < 0 {
                self.d <<= shift;
            } else {
                self.n <<= shift;
            }
        }
        self
    }
}
