//! `math/bits`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::math::bits as b;
use dashu_int::IBig;

use crate::arg::{big, bounded, from_big, std};

const I: Kind = Kind::INT;

type R = Result<Val, CallError>;

fn uint(c: &mut Call<'_>, i: usize) -> Result<u64, CallError> {
    let v = bounded(c, i, 0, u64::MAX.into(), "uint")?;
    Ok(u64::try_from(v).unwrap_or(u64::MAX))
}

/// `Lsh(x, n)`: Go's `nat.lsh` allocates `len(x)+n/64+1` words for a non-zero `x`; a length
/// past `maxAlloc` (2^48 bytes on 64-bit) panics in `makeslice`, which the builtin call
/// reports.
fn lsh(c: &mut Call<'_>) -> R {
    const MAX_WORDS: u64 = (1 << 48) / 8;
    let x = big(c, 0)?;
    let n = uint(c, 1)?;
    if x != IBig::ZERO {
        let words = u64::try_from(b::len(&x)).unwrap_or(u64::MAX).div_ceil(64) + n / 64 + 1;
        if words > MAX_WORDS {
            return Err(CallError::new("runtime error: makeslice: len out of range"));
        }
    }
    let n = usize::try_from(n)
        .map_err(|_| CallError::new("runtime error: makeslice: len out of range"))?;
    Ok(from_big(&b::lsh(&x, n)))
}

/// `Rsh(x, n)`: any shift is fine (the result is 0 or -1 once `n` passes the length of `x`).
fn rsh(c: &mut Call<'_>) -> R {
    let x = big(c, 0)?;
    let n = usize::try_from(uint(c, 1)?).unwrap_or(usize::MAX);
    Ok(from_big(&b::rsh(&x, n)))
}

fn op2(c: &mut Call<'_>, g: fn(&IBig, &IBig) -> IBig) -> R {
    let x = big(c, 0)?;
    Ok(from_big(&g(&x, &big(c, 1)?)))
}

pub fn package() -> Package {
    Package::new("math/bits")
        .func("Lsh", &[I, I], I, lsh)
        .func("Rsh", &[I, I], I, rsh)
        .func("At", &[I, I], I, |c| {
            let x = big(c, 0)?;
            Ok(Val::int(i64::from(b::at(&x, uint(c, 1)?).map_err(std)?)))
        })
        .func("Set", &[I, I, I], I, |c| {
            let x = big(c, 0)?;
            let i = c.int(1)?;
            let bit = uint(c, 2)?;
            Ok(from_big(&b::set(&x, i, bit).map_err(std)?))
        })
        .func("And", &[I, I], I, |c| op2(c, b::and))
        .func("Or", &[I, I], I, |c| op2(c, b::or))
        .func("Xor", &[I, I], I, |c| op2(c, b::xor))
        .func("Clear", &[I, I], I, |c| op2(c, b::clear))
        .func("OnesCount", &[I], I, |c| {
            let n = b::ones_count(&big(c, 0)?);
            Ok(Val::int(i64::try_from(n).unwrap_or(i64::MAX)))
        })
        .func("Len", &[I], I, |c| {
            let n = b::len(&big(c, 0)?);
            Ok(Val::int(i64::try_from(n).unwrap_or(i64::MAX)))
        })
}
