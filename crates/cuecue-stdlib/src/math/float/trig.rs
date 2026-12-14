//! `Sin`, `Cos`, `Tan`, `Asin`, `Acos`, `Atan`, `Atan2` (Go's Cephes-derived ports).

#![allow(
    clippy::unreadable_literal,
    clippy::excessive_precision,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::float_cmp,
    clippy::approx_constant,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::manual_midpoint,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::wildcard_imports
)] // verbatim Go constants and names

use super::fma;
use super::tables::{COS, MPI4, SIN, TANP, TANQ};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

const PI4A: f64 = 7.85398125648498535156e-1;
const PI4B: f64 = 3.77489470793079817668e-8;
const PI4C: f64 = 2.69515142907905952645e-15;
/// Go's constant `4 / Pi`, rounded once.
const FOUR_OVER_PI: f64 = 1.2732395447351628;
const REDUCE_THRESHOLD: f64 = (1u64 << 29) as f64;

/// Go's `trigReduce`: Payne–Hanek reduction for huge arguments.
fn trig_reduce(x: f64) -> (u64, f64) {
    if x < FRAC_PI_4 {
        return (0, x);
    }
    let mut ix = x.to_bits();
    let exp = ((ix >> 52) & 0x7ff) as i64 - 1023 - 52;
    ix &= !(0x7ff << 52);
    ix |= 1 << 52;
    let (digit, bitshift) = (((exp + 61) / 64) as usize, ((exp + 61) % 64) as u32);
    let word =
        |i: usize| (MPI4[i] << bitshift) | MPI4[i + 1].checked_shr(64 - bitshift).unwrap_or(0);
    let (z0, z1, z2) = (word(digit), word(digit + 1), word(digit + 2));
    let mul = |a: u64| {
        let p = u128::from(a) * u128::from(ix);
        ((p >> 64) as u64, p as u64)
    };
    let (z2hi, _) = mul(z2);
    let (z1hi, z1lo) = mul(z1);
    let z0lo = z0.wrapping_mul(ix);
    let (lo, c) = z1lo.overflowing_add(z2hi);
    let mut hi = z0lo.wrapping_add(z1hi).wrapping_add(u64::from(c));
    let mut j = hi >> 61;
    hi = hi << 3 | lo >> 61;
    let lz = hi.leading_zeros() + 1;
    let e = 1023 - u64::from(lz);
    hi = hi.checked_shl(lz).unwrap_or(0) | lo.checked_shr(64 - lz).unwrap_or(0);
    hi >>= 64 - 52;
    hi |= e << 52;
    let mut z = f64::from_bits(hi);
    if j & 1 == 1 {
        j = (j + 1) & 7;
        z -= 1.0;
    }
    (j, z * FRAC_PI_4)
}

/// The octant `j` and the reduced argument `z` of `x >= 0`.
fn reduce(x: f64, wrap: bool) -> (u64, f64) {
    if x >= REDUCE_THRESHOLD {
        return trig_reduce(x);
    }
    let mut j = (x * FOUR_OVER_PI) as u64;
    let mut y = j as f64;
    if j & 1 == 1 {
        j += 1;
        y += 1.0;
    }
    if wrap {
        j &= 7;
    }
    (j, fma(-y, PI4C, fma(-y, PI4B, fma(-y, PI4A, x))))
}

fn poly(c: &[f64; 6], zz: f64) -> f64 {
    c[1..].iter().fold(c[0], |acc, &k| fma(acc, zz, k))
}

fn sin_kernel(z: f64, zz: f64) -> f64 {
    fma(z * zz, poly(&SIN, zz), z)
}

fn cos_kernel(zz: f64) -> f64 {
    fma(zz * zz, poly(&COS, zz), fma(-0.5, zz, 1.0))
}

/// `Cos(x)`.
pub fn cos(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() {
        return f64::NAN;
    }
    let (mut j, z) = reduce(x.abs(), true);
    let mut sign = false;
    if j > 3 {
        j -= 4;
        sign = !sign;
    }
    if j > 1 {
        sign = !sign;
    }
    let zz = z * z;
    let y = if j == 1 || j == 2 {
        sin_kernel(z, zz)
    } else {
        cos_kernel(zz)
    };
    if sign { -y } else { y }
}

/// `Sin(x)`.
pub fn sin(x: f64) -> f64 {
    if x == 0.0 || x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return f64::NAN;
    }
    let mut sign = x < 0.0;
    let (mut j, z) = reduce(x.abs(), true);
    if j > 3 {
        sign = !sign;
        j -= 4;
    }
    let zz = z * z;
    let y = if j == 1 || j == 2 {
        cos_kernel(zz)
    } else {
        sin_kernel(z, zz)
    };
    if sign { -y } else { y }
}

/// Go's `Sincos`.
pub(super) fn sincos(x: f64) -> (f64, f64) {
    if x == 0.0 {
        return (x, 1.0);
    }
    if x.is_nan() || x.is_infinite() {
        return (f64::NAN, f64::NAN);
    }
    let (mut sin_sign, mut cos_sign) = (x < 0.0, false);
    let (mut j, z) = reduce(x.abs(), true);
    if j > 3 {
        j -= 4;
        sin_sign = !sin_sign;
        cos_sign = !cos_sign;
    }
    if j > 1 {
        cos_sign = !cos_sign;
    }
    let zz = z * z;
    let (mut s, mut c) = (sin_kernel(z, zz), cos_kernel(zz));
    if j == 1 || j == 2 {
        (s, c) = (c, s);
    }
    (if sin_sign { -s } else { s }, if cos_sign { -c } else { c })
}

/// `Tan(x)`.
pub fn tan(x: f64) -> f64 {
    if x == 0.0 || x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return f64::NAN;
    }
    let sign = x < 0.0;
    let (j, z) = reduce(x.abs(), false);
    let zz = z * z;
    let mut y = if zz > 1e-14 {
        let p = fma(fma(TANP[0], zz, TANP[1]), zz, TANP[2]);
        let q = fma(
            fma(fma(zz + TANQ[1], zz, TANQ[2]), zz, TANQ[3]),
            zz,
            TANQ[4],
        );
        fma(z, zz * p / q, z)
    } else {
        z
    };
    if j & 2 == 2 {
        y = -1.0 / y;
    }
    if sign { -y } else { y }
}

/// `Asin(x)`.
pub fn asin(x: f64) -> f64 {
    if x == 0.0 {
        return x;
    }
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    if x > 1.0 {
        return f64::NAN;
    }
    let temp = fma(-x, x, 1.0).sqrt();
    let temp = if x > 0.7 {
        FRAC_PI_2 - satan(temp / x)
    } else {
        satan(x / temp)
    };
    if sign { -temp } else { temp }
}

/// `Acos(x)`.
pub fn acos(x: f64) -> f64 {
    FRAC_PI_2 - asin(x)
}

fn xatan(x: f64) -> f64 {
    const P: [f64; 5] = [
        -8.750608600031904122785e-01,
        -1.615753718733365076637e+01,
        -7.500855792314704667340e+01,
        -1.228866684490136173410e+02,
        -6.485021904942025371773e+01,
    ];
    const Q: [f64; 5] = [
        2.485846490142306297962e+01,
        1.650270098316988542046e+02,
        4.328810604912902668951e+02,
        4.853903996359136964868e+02,
        1.945506571482613964425e+02,
    ];
    let z = x * x;
    let p = P[1..].iter().fold(P[0], |acc, &k| fma(acc, z, k));
    let q = Q[1..].iter().fold(z + Q[0], |acc, &k| fma(acc, z, k));
    fma(x, z * p / q, x)
}

fn satan(x: f64) -> f64 {
    const MOREBITS: f64 = 6.123233995736765886130e-17;
    const TAN3PIO8: f64 = 2.41421356237309504880;
    if x <= 0.66 {
        return xatan(x);
    }
    if x > TAN3PIO8 {
        return FRAC_PI_2 - xatan(1.0 / x) + MOREBITS;
    }
    FRAC_PI_4 + xatan((x - 1.0) / (x + 1.0)) + 0.5 * MOREBITS
}

/// `Atan(x)`.
pub fn atan(x: f64) -> f64 {
    if x == 0.0 {
        x
    } else if x > 0.0 {
        satan(x)
    } else {
        -satan(-x)
    }
}

/// `Atan2(y, x)`.
pub fn atan2(y: f64, x: f64) -> f64 {
    const THREE_PI_4: f64 = 2.356194490192345;
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    if y == 0.0 {
        return if x >= 0.0 && !x.is_sign_negative() {
            0f64.copysign(y)
        } else {
            PI.copysign(y)
        };
    }
    if x == 0.0 {
        return FRAC_PI_2.copysign(y);
    }
    if x.is_infinite() {
        return match (x > 0.0, y.is_infinite()) {
            (true, true) => FRAC_PI_4.copysign(y),
            (true, false) => 0f64.copysign(y),
            (false, true) => THREE_PI_4.copysign(y),
            (false, false) => PI.copysign(y),
        };
    }
    if y.is_infinite() {
        return FRAC_PI_2.copysign(y);
    }
    let q = atan(y / x);
    if x < 0.0 {
        if q <= 0.0 { q + PI } else { q - PI }
    } else {
        q
    }
}
