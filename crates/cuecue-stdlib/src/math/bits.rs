//! `math/bits`: bit operations on arbitrary-precision integers, with Go `big.Int` semantics
//! (two's complement for negative operands; `OnesCount` and `Len` use the magnitude).

use crate::StdError;
use dashu_int::IBig;
use dashu_int::ops::UnsignedAbs;

/// `Lsh(x, n)`.
pub fn lsh(x: &IBig, n: usize) -> IBig {
    x << n
}

/// `Rsh(x, n)`: rounds toward negative infinity.
pub fn rsh(x: &IBig, n: usize) -> IBig {
    x >> n
}

/// `At(x, i)`: bit `i` of the two's complement of `x`.
pub fn at(x: &IBig, i: u64) -> Result<u8, StdError> {
    let i = (i <= i32::MAX.unsigned_abs().into())
        .then(|| usize::try_from(i).ok())
        .flatten();
    let i = i.ok_or_else(|| StdError::new("bit index too large"))?;
    Ok(u8::from((x >> i) & IBig::ONE == IBig::ONE))
}

/// `Set(x, i, bit)`.
pub fn set(x: &IBig, i: i64, bit: u64) -> Result<IBig, StdError> {
    let Ok(i) = usize::try_from(i) else {
        return Err(StdError::new("negative bit index"));
    };
    let mask = IBig::ONE << i;
    match bit {
        0 => Ok(x & !mask),
        1 => Ok(x | mask),
        _ => Err(StdError::new("set bit is not 0 or 1")),
    }
}

/// `And(a, b)`.
pub fn and(a: &IBig, b: &IBig) -> IBig {
    a & b
}

/// `Or(a, b)`.
pub fn or(a: &IBig, b: &IBig) -> IBig {
    a | b
}

/// `Xor(a, b)`.
pub fn xor(a: &IBig, b: &IBig) -> IBig {
    a ^ b
}

/// `Clear(a, b)`: `a &^ b`.
pub fn clear(a: &IBig, b: &IBig) -> IBig {
    a & !b.clone()
}

/// `OnesCount(x)`: set bits of `|x|`.
pub fn ones_count(x: &IBig) -> usize {
    x.unsigned_abs().count_ones()
}

/// `Len(x)`: bit length of `|x|`.
pub fn len(x: &IBig) -> usize {
    dashu_int::ops::BitTest::bit_len(&x.unsigned_abs())
}
