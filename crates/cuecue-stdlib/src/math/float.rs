//! The `float64` functions of `math`: ports of Go 1.27's `math` package as compiled for
//! darwin/arm64, the platform of the pinned `cue` binary.
//!
//! On arm64 the Go compiler fuses `a ± x*y` into one fused multiply-add wherever the product is
//! not explicitly converted, and `Exp` is an FMA-based assembly routine. The ports spell every
//! such fusion out with [`fma`] so results match bit for bit. When both operands of a sum are
//! products, Go fuses the second one.

#![allow(
    clippy::unreadable_literal,
    clippy::excessive_precision,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::float_cmp,
    clippy::approx_constant,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::manual_midpoint
)] // verbatim Go constants and names
mod bessel;
mod hyper;
mod special;
mod tables;
mod trig;

pub use bessel::{j0, j1, jn, y0, y1, yn};
pub use hyper::{acosh, asinh, atanh, cosh, expm1, log1p, sinh, tanh};
pub use special::{erf, erfc, erfcinv, erfinv, gamma};
pub use trig::{acos, asin, atan, atan2, cos, sin, tan};

const SHIFT: u32 = 52;
const MASK: u64 = 0x7ff;
const BIAS: i64 = 1023;
const SMALLEST_NORMAL: f64 = 2.2250738585072014e-308;

/// `x*y + z` with one rounding (arm64 `FMADDD`).
fn fma(x: f64, y: f64, z: f64) -> f64 {
    x.mul_add(y, z)
}

/// Go's `normalize`: scales subnormals into the normal range.
fn normalize(x: f64) -> (f64, i64) {
    if x.abs() < SMALLEST_NORMAL {
        (x * (1u64 << 52) as f64, -52)
    } else {
        (x, 0)
    }
}

fn exp_field(x: f64) -> i64 {
    i64::try_from((x.to_bits() >> SHIFT) & MASK).unwrap_or(0)
}

/// Go's `Frexp`.
fn frexp(f: f64) -> (f64, i64) {
    if f == 0.0 || !f.is_finite() {
        return (f, 0);
    }
    let (f, e) = normalize(f);
    let mut x = f.to_bits();
    let exp = e + exp_field(f) - BIAS + 1;
    x &= !(MASK << SHIFT);
    x |= 1022 << SHIFT;
    (f64::from_bits(x), exp)
}

/// `Ldexp(frac, exp)`.
pub fn ldexp(frac: f64, exp: i64) -> f64 {
    if frac == 0.0 || !frac.is_finite() {
        return frac;
    }
    let (frac, e) = normalize(frac);
    let mut exp = exp.saturating_add(e).saturating_add(exp_field(frac) - BIAS);
    if exp < -1075 {
        return 0f64.copysign(frac);
    }
    if exp > 1023 {
        return f64::INFINITY.copysign(frac);
    }
    let mut m = 1.0;
    if exp < -1022 {
        exp += 53;
        m = 1.0 / (1u64 << 53) as f64;
    }
    let mut x = frac.to_bits();
    x &= !(MASK << SHIFT);
    x |= u64::try_from(exp + BIAS).unwrap_or(0) << SHIFT;
    m * f64::from_bits(x)
}

/// Go's `Modf`: `(integer part, fractional part)`.
fn modf(f: f64) -> (f64, f64) {
    let i = f.trunc();
    (i, (f - i).copysign(f))
}

/// `Sqrt(x)` (a hardware instruction in Go too).
pub fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

/// Go's arm64 assembly `Exp`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)] // as the asm does
fn exp(x: f64) -> f64 {
    const LN2HI: f64 = 6.93147180369123816490e-01;
    const LN2LO: f64 = 1.90821492927058770002e-10;
    const LOG2E: f64 = 1.44269504088896338700e+00;
    const OVERFLOW: f64 = 7.09782712893383973096e+02;
    const UNDERFLOW: f64 = -7.45133219101941108420e+02;
    const P1: f64 = 1.66666666666666657415e-01;
    const P2: f64 = -2.77777777770155933842e-03;
    const P3: f64 = 6.61375632143793436117e-05;
    const P4: f64 = -1.65339022054652515390e-06;
    const P5: f64 = 4.13813679705723846039e-08;
    if x.is_nan() {
        return x;
    }
    if x > OVERFLOW {
        return f64::INFINITY;
    }
    if x < UNDERFLOW {
        return 0.0;
    }
    if x.abs() < f64::from_bits(0x3e30_0000_0000_0000) {
        return 1.0 + x;
    }
    let k = if x < 0.0 {
        fma(LOG2E, x, -0.5)
    } else {
        fma(LOG2E, x, 0.5)
    };
    let ki = k as i64;
    let k = ki as f64;
    let hi = fma(-k, LN2HI, x);
    let lo = k * LN2LO;
    let r = hi - lo;
    let t = r * r;
    let mut c = fma(t, P5, P4);
    c = fma(t, c, P3);
    c = fma(t, c, P2);
    c = fma(t, c, P1);
    c = fma(-t, c, r);
    let y = 1.0 - ((lo - (r * c) / (2.0 - c)) - hi);
    // Inline Ldexp(y, k) without range checks.
    let bits = y.to_bits();
    let mut e = i64::try_from(bits >> 52).unwrap_or(0) + ki;
    let mut m = 1.0;
    if e < 1 {
        e += 52;
        m = f64::from_bits(0x3cb0_0000_0000_0000);
    }
    let bits = (bits & 0x000f_ffff_ffff_ffff) | ((e as u64) << 52);
    m * f64::from_bits(bits)
}

/// Go's `Log` (pure Go on arm64).
fn log(x: f64) -> f64 {
    const LN2HI: f64 = 6.93147180369123816490e-01;
    const LN2LO: f64 = 1.90821492927058770002e-10;
    const L1: f64 = 6.666666666666735130e-01;
    const L2: f64 = 3.999999999940941908e-01;
    const L3: f64 = 2.857142874366239149e-01;
    const L4: f64 = 2.222219843214978396e-01;
    const L5: f64 = 1.818357216161805012e-01;
    const L6: f64 = 1.531383769920937332e-01;
    const L7: f64 = 1.479819860511658591e-01;
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    let (mut f1, mut ki) = frexp(x);
    if f1 < std::f64::consts::FRAC_1_SQRT_2 {
        f1 *= 2.0;
        ki -= 1;
    }
    let f = f1 - 1.0;
    #[allow(clippy::cast_precision_loss)]
    let k = ki as f64;
    let s = f / (2.0 + f);
    let s2 = s * s;
    let s4 = s2 * s2;
    let t1a = fma(s4, fma(s4, fma(s4, L7, L5), L3), L1);
    let t2 = s4 * fma(s4, fma(s4, L6, L4), L2);
    let r = fma(s2, t1a, t2); // t1 + t2, fusing t1 = s2*t1a (objdump)
    let hf = 0.5 * f; // hfsq = hf*f, fused into each use
    let inner = fma(s, fma(hf, f, r), k * LN2LO); // s*(hfsq+R) + k*Ln2Lo
    fma(k, LN2HI, -(fma(hf, f, -inner) - f))
}

/// `Hypot(p, q)`.
pub fn hypot(p: f64, q: f64) -> f64 {
    let (mut p, mut q) = (p.abs(), q.abs());
    if p == f64::INFINITY || q == f64::INFINITY {
        return f64::INFINITY;
    }
    if p.is_nan() || q.is_nan() {
        return f64::NAN;
    }
    if p < q {
        (p, q) = (q, p);
    }
    if p == 0.0 {
        return 0.0;
    }
    q /= p;
    p * fma(q, q, 1.0).sqrt()
}

/// `Mod(x, y)`: the remainder of `x/y` with the sign of `x`.
pub fn modulo(x: f64, y: f64) -> f64 {
    if y == 0.0 || x.is_infinite() || x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    let y = y.abs();
    let (yfr, yexp) = frexp(y);
    let mut r = x.abs();
    while r >= y {
        let (rfr, mut rexp) = frexp(r);
        if rfr < yfr {
            rexp -= 1;
        }
        r -= ldexp(y, rexp - yexp);
    }
    if x < 0.0 { -r } else { r }
}

/// `Remainder(x, y)`: IEEE 754 remainder.
pub fn remainder(x: f64, y: f64) -> f64 {
    const TINY: f64 = 4.45014771701440276618e-308;
    const HALF_MAX: f64 = f64::MAX / 2.0;
    if x.is_nan() || y.is_nan() || x.is_infinite() || y == 0.0 {
        return f64::NAN;
    }
    if y.is_infinite() {
        return x;
    }
    let sign = x < 0.0;
    let (mut x, y) = (if sign { -x } else { x }, y.abs()); // Go negates, keeping -0
    if x == y {
        return if sign { -0.0 } else { 0.0 };
    }
    if y <= HALF_MAX {
        x = modulo(x, y + y);
    }
    if y < TINY {
        if x + x > y {
            x -= y;
            if x + x >= y {
                x -= y;
            }
        }
    } else {
        let half = 0.5 * y;
        if x > half {
            x -= y;
            if x >= half {
                x -= y;
            }
        }
    }
    if sign { -x } else { x }
}

/// `Ilogb(x)`: the binary exponent.
pub fn ilogb(x: f64) -> i64 {
    if x == 0.0 {
        return i64::from(i32::MIN);
    }
    if !x.is_finite() {
        return i64::from(i32::MAX);
    }
    let (x, e) = normalize(x);
    exp_field(x) - BIAS + e
}

/// `Logb(x)`.
pub fn logb(x: f64) -> f64 {
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    if x.is_nan() {
        return x;
    }
    #[allow(clippy::cast_precision_loss)]
    let e = ilogb(x) as f64;
    e
}
