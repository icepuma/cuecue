//! `Sinh`, `Cosh`, `Tanh`, `Asinh`, `Acosh`, `Atanh`, `Expm1`, `Log1p`.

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

use super::tables::{TANHP, TANHQ};
use super::{exp, fma, log};
use std::f64::consts::LN_2;

/// `Sinh(x)`.
pub fn sinh(x: f64) -> f64 {
    const P: [f64; 4] = [
        -0.2630563213397497062819489e+2,
        -0.2894211355989563807284660366e+4,
        -0.8991272022039509355398013511e+5,
        -0.6307673640497716991184787251e+6,
    ];
    const Q: [f64; 3] = [
        -0.173678953558233699533450911e+3,
        0.1521517378790019070696485176e+5,
        -0.6307673640497716991212077277e+6,
    ];
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    let temp = if x > 21.0 {
        exp(x) * 0.5
    } else if x > 0.5 {
        let ex = exp(x);
        (ex - 1.0 / ex) * 0.5
    } else {
        let sq = x * x;
        let p = P[1..].iter().fold(P[0], |acc, &k| fma(acc, sq, k)) * x;
        let q = Q[1..].iter().fold(sq + Q[0], |acc, &k| fma(acc, sq, k));
        p / q
    };
    if sign { -temp } else { temp }
}

/// `Cosh(x)`.
pub fn cosh(x: f64) -> f64 {
    let x = x.abs();
    if x > 21.0 {
        return exp(x) * 0.5;
    }
    let ex = exp(x);
    (ex + 1.0 / ex) * 0.5
}

/// `Tanh(x)`.
pub fn tanh(x: f64) -> f64 {
    const MAXLOG: f64 = 8.8029691931113054295988e+01;
    let z = x.abs();
    if z > 0.5 * MAXLOG {
        return if x < 0.0 { -1.0 } else { 1.0 };
    }
    if z >= 0.625 {
        let s = exp(2.0 * z);
        let z = 1.0 - 2.0 / (s + 1.0);
        return if x < 0.0 { -z } else { z };
    }
    if x == 0.0 {
        return x;
    }
    let s = x * x;
    let p = fma(fma(TANHP[0], s, TANHP[1]), s, TANHP[2]);
    let q = fma(fma(s + TANHQ[0], s, TANHQ[1]), s, TANHQ[2]);
    x + x * s * p / q
}

/// `Asinh(x)`.
pub fn asinh(x: f64) -> f64 {
    const NEAR_ZERO: f64 = 1.0 / (1u64 << 28) as f64;
    const LARGE: f64 = (1u64 << 28) as f64;
    if x.is_nan() || x.is_infinite() {
        return x;
    }
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    let temp = if x > LARGE {
        log(x) + LN_2
    } else if x > 2.0 {
        log(2.0 * x + 1.0 / (fma(x, x, 1.0).sqrt() + x))
    } else if x < NEAR_ZERO {
        x
    } else {
        log1p(x + x * x / (1.0 + fma(x, x, 1.0).sqrt()))
    };
    if sign { -temp } else { temp }
}

/// `Acosh(x)`.
pub fn acosh(x: f64) -> f64 {
    const LARGE: f64 = (1u64 << 28) as f64;
    if x < 1.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 1.0 {
        return 0.0;
    }
    if x >= LARGE {
        return log(x) + LN_2;
    }
    if x > 2.0 {
        return log(2.0 * x - 1.0 / (x + fma(x, x, -1.0).sqrt()));
    }
    let t = x - 1.0;
    log1p(t + fma(t, t, 2.0 * t).sqrt())
}

/// `Atanh(x)`.
pub fn atanh(x: f64) -> f64 {
    const NEAR_ZERO: f64 = 1.0 / (1u64 << 28) as f64;
    if x < -1.0 || x > 1.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 1.0 || x == -1.0 {
        return f64::INFINITY.copysign(x);
    }
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    let temp = if x < NEAR_ZERO {
        x
    } else if x < 0.5 {
        let t = x + x;
        0.5 * log1p(t + t * x / (1.0 - x))
    } else {
        0.5 * log1p((x + x) / (1.0 - x))
    };
    if sign { -temp } else { temp }
}

/// `Expm1(x)`: `e**x - 1`, accurate near zero.
pub fn expm1(x: f64) -> f64 {
    const OTHRESHOLD: f64 = 7.09782712893383973096e+02;
    const LN2_X56: f64 = 3.88162421113569373274e+01;
    const LN2_HALF_X3: f64 = 1.03972077083991796413e+00;
    const LN2_HALF: f64 = 3.46573590279972654709e-01;
    const LN2HI: f64 = 6.93147180369123816490e-01;
    const LN2LO: f64 = 1.90821492927058770002e-10;
    const INV_LN2: f64 = 1.44269504088896338700e+00;
    const TINY: f64 = 1.0 / (1u64 << 54) as f64;
    const Q: [f64; 5] = [
        -3.33333333333331316428e-02,
        1.58730158725481460165e-03,
        -7.93650757867487942473e-05,
        4.00821782732936239552e-06,
        -2.01099218183624371326e-07,
    ];
    if x == f64::INFINITY || x.is_nan() {
        return x;
    }
    if x == f64::NEG_INFINITY {
        return -1.0;
    }
    let sign = x < 0.0;
    let absx = x.abs();
    if absx >= LN2_X56 {
        if sign {
            return -1.0;
        }
        if absx >= OTHRESHOLD {
            return f64::INFINITY;
        }
    }
    let mut x = x;
    let mut c = 0.0;
    let k: i64;
    if absx > LN2_HALF {
        let (hi, lo);
        if absx < LN2_HALF_X3 {
            if sign {
                (hi, lo, k) = (x + LN2HI, -LN2LO, -1);
            } else {
                (hi, lo, k) = (x - LN2HI, LN2LO, 1);
            }
        } else {
            k = if sign {
                fma(INV_LN2, x, -0.5)
            } else {
                fma(INV_LN2, x, 0.5)
            } as i64;
            let t = k as f64;
            hi = fma(-t, LN2HI, x);
            lo = t * LN2LO;
        }
        x = hi - lo;
        c = (hi - x) - lo;
    } else if absx < TINY {
        return x;
    } else {
        k = 0;
    }
    let hfx = 0.5 * x;
    let hxs = x * hfx;
    let r1 = fma(
        hxs,
        Q[..4].iter().rev().fold(Q[4], |acc, &q| fma(hxs, acc, q)),
        1.0,
    );
    let t = fma(-r1, hfx, 3.0);
    let q = (r1 - t) / fma(-x, t, 6.0);
    let mut e = hxs * q;
    if k == 0 {
        return x - fma(-x, hfx, x * e); // x*e - hxs
    }
    e = fma(x, fma(hxs, q, -c), -c); // x*(e-c) - c, fusing e = hxs*q
    e = fma(-x, hfx, e); // e -= hxs
    match k {
        -1 => return fma(0.5, x - e, -0.5),
        1 => {
            if x < -0.25 {
                return -2.0 * (e - (x + 0.5));
            }
            return fma(2.0, x - e, 1.0);
        }
        _ if k <= -2 || k > 56 => {
            let y = 1.0 - (e - x);
            let y = f64::from_bits(y.to_bits().wrapping_add((k as u64) << 52));
            return y - 1.0;
        }
        _ => {}
    }
    if k < 20 {
        let t = f64::from_bits(0x3ff0_0000_0000_0000 - (0x0020_0000_0000_0000 >> k));
        let y = t - (e - x);
        return f64::from_bits(y.to_bits().wrapping_add((k as u64) << 52));
    }
    let t = f64::from_bits(((0x3ff - k) as u64) << 52);
    let y = x - (e + t) + 1.0;
    f64::from_bits(y.to_bits().wrapping_add((k as u64) << 52))
}

/// `Log1p(x)`: `log(1 + x)`, accurate near zero.
pub fn log1p(x: f64) -> f64 {
    const SQRT2_M1: f64 = 4.142135623730950488017e-01;
    const SQRT2_HALF_M1: f64 = -2.928932188134524755992e-01;
    const SMALL: f64 = 1.0 / (1u64 << 29) as f64;
    const TINY: f64 = 1.0 / (1u64 << 54) as f64;
    const TWO53: f64 = (1u64 << 53) as f64;
    const LN2HI: f64 = 6.93147180369123816490e-01;
    const LN2LO: f64 = 1.90821492927058770002e-10;
    const LP: [f64; 7] = [
        6.666666666666735130e-01,
        3.999999999940941908e-01,
        2.857142874366239149e-01,
        2.222219843214978396e-01,
        1.818357216161805012e-01,
        1.531383769920937332e-01,
        1.479819860511658591e-01,
    ];
    if x < -1.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == -1.0 {
        return f64::NEG_INFINITY;
    }
    if x == f64::INFINITY {
        return f64::INFINITY;
    }
    let absx = x.abs();
    let mut f = 0.0;
    let mut iu = 0u64;
    let mut k = 1i64;
    if absx < SQRT2_M1 {
        if absx < SMALL {
            if absx < TINY {
                return x;
            }
            return fma(-(x * x), 0.5, x);
        }
        if x > SQRT2_HALF_M1 {
            k = 0;
            f = x;
            iu = 1;
        }
    }
    let mut c = 0.0;
    if k != 0 {
        let mut u;
        if absx < TWO53 {
            u = 1.0 + x;
            iu = u.to_bits();
            k = (iu >> 52) as i64 - 1023;
            c = if k > 0 { 1.0 - (u - x) } else { x - (u - 1.0) };
            c /= u;
        } else {
            u = x;
            iu = u.to_bits();
            k = (iu >> 52) as i64 - 1023;
            c = 0.0;
        }
        iu &= 0x000f_ffff_ffff_ffff;
        if iu < 0x0006_a09e_667f_3bcd {
            u = f64::from_bits(iu | 0x3ff0_0000_0000_0000);
        } else {
            k += 1;
            u = f64::from_bits(iu | 0x3fe0_0000_0000_0000);
            iu = (0x0010_0000_0000_0000 - iu) >> 2;
        }
        f = u - 1.0;
    }
    let hf = 0.5 * f; // hfsq = hf*f, fused into each use
    let kf = k as f64;
    if iu == 0 {
        if f == 0.0 {
            if k == 0 {
                return 0.0;
            }
            c = fma(kf, LN2LO, c);
            return fma(kf, LN2HI, c);
        }
        let hfsq = hf * f;
        let rr = fma(-0.66666666666666666, f, 1.0); // R = hfsq * rr
        if k == 0 {
            return fma(-hfsq, rr, f);
        }
        let inner = fma(hfsq, rr, -fma(kf, LN2LO, c)) - f;
        return fma(kf, LN2HI, -inner);
    }
    let s = f / (2.0 + f);
    let z = s * s;
    let p = LP[..6].iter().rev().fold(LP[6], |acc, &l| fma(z, acc, l));
    let hfsq_r = fma(hf, f, z * p); // hfsq + R, fusing hfsq = hf*f
    if k == 0 {
        return f - fma(-s, hfsq_r, hf * f);
    }
    let inner = fma(s, hfsq_r, fma(kf, LN2LO, c));
    fma(kf, LN2HI, -(fma(hf, f, -inner) - f))
}
