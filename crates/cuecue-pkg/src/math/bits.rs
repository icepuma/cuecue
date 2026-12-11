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

fn shift(c: &mut Call<'_>, g: fn(&IBig, usize) -> IBig) -> R {
    let x = big(c, 0)?;
    let n = usize::try_from(uint(c, 1)?).map_err(|_| CallError::new("shift too large"))?;
    // ponytail: Go would try to allocate; a shift past 2^32 bits is refused here instead.
    if n > 1 << 32 {
        return Err(CallError::new("shift too large"));
    }
    Ok(from_big(&g(&x, n)))
}

fn op2(c: &mut Call<'_>, g: fn(&IBig, &IBig) -> IBig) -> R {
    let x = big(c, 0)?;
    Ok(from_big(&g(&x, &big(c, 1)?)))
}

pub fn package() -> Package {
    Package::new("math/bits")
        .func("Lsh", &[I, I], I, |c| shift(c, b::lsh))
        .func("Rsh", &[I, I], I, |c| shift(c, b::rsh))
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
