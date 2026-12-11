//! `math` and `math/bits`.
//!
//! CUE's `math` mixes two number models. The functions here take and return `f64` because Go
//! CUE converts their arguments to `float64` (results are exported via the shortest decimal that
//! round-trips). The rest work on apd decimals and are bound in the evaluator over `cuecue-num`:
//! `Abs`, `Copysign`, `Dim`, `Cbrt`, `Exp`, `Exp2`, `Log`, `Log10`, `Log2`, `Pow`, `Pow10`,
//! `Signbit`, `Floor`, `Ceil`, `Trunc`, `Round`, `RoundToEven` and `MultipleOf`. `Jacobi` is on
//! integers and lives here.

pub mod bits;
mod float;

pub use float::*;

use crate::StdError;
use dashu_int::ops::UnsignedAbs;
use dashu_int::{IBig, UBig};

/// `Jacobi(x, y)`: the Jacobi symbol; `y` must be odd. Go's `big.Jacobi`.
#[allow(clippy::many_single_char_names)] // Go's names
pub fn jacobi(x: &IBig, y: &IBig) -> Result<i64, StdError> {
    if (y & IBig::ONE) != IBig::ONE {
        return Err(StdError::new(format!(
            "big: invalid 2nd argument to Int.Jacobi: need odd integer but got {y}"
        )));
    }
    let mut j = 1;
    if *y < IBig::ZERO && *x < IBig::ZERO {
        j = -1;
    }
    let low = |v: &UBig| v.to_le_bytes().first().copied().unwrap_or(0);
    let mut b = y.clone().unsigned_abs();
    let m = IBig::from(b.clone());
    let mut a = (((x % &m) + &m) % &m).unsigned_abs(); // x mod |y|, Euclidean
    loop {
        if b == UBig::ONE {
            return Ok(j);
        }
        a %= &b;
        let Some(s) = a.trailing_zeros() else {
            return Ok(0);
        };
        if s & 1 != 0 && matches!(low(&b) & 7, 3 | 5) {
            j = -j;
        }
        let c = &a >> s;
        if low(&b) & 3 == 3 && low(&c) & 3 == 3 {
            j = -j;
        }
        a = std::mem::replace(&mut b, c);
    }
}
