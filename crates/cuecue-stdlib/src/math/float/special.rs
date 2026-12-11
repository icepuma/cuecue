//! `Erf`, `Erfc`, `Erfinv`, `Erfcinv`, `Gamma`.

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

use super::tables::*;
use super::trig::sin;
use super::{exp, fma, frexp, ldexp, log, modf};
use std::f64::consts::{LN_2, PI};

/// `c[0] + z*(c[1] + z*(… + z*c[n]))`, fused at every step as Go compiles it.
fn ev(z: f64, c: &[f64]) -> f64 {
    let (last, rest) = c.split_last().unwrap_or((&0.0, &[]));
    rest.iter().rev().fold(*last, |acc, &k| fma(z, acc, k))
}

/// The tail of `erf`/`erfc` for `|x| >= 1.25`: `exp(-x*x - 0.5625 + R/S)`, in two pieces.
fn erf_tail(x: f64) -> f64 {
    let s = 1.0 / (x * x);
    let (r, ss) = if x < 2.857142857142857 {
        (
            ev(s, &[RA0, RA1, RA2, RA3, RA4, RA5, RA6, RA7]),
            ev(s, &[1.0, SA1, SA2, SA3, SA4, SA5, SA6, SA7, SA8]),
        )
    } else {
        (
            ev(s, &[RB0, RB1, RB2, RB3, RB4, RB5, RB6]),
            ev(s, &[1.0, SB1, SB2, SB3, SB4, SB5, SB6, SB7]),
        )
    };
    let z = f64::from_bits(x.to_bits() & 0xffff_ffff_0000_0000);
    exp(fma(-z, z, -0.5625)) * exp(fma(z - x, z + x, r / ss))
}

fn erf_small_ratio(x: f64) -> f64 {
    let z = x * x;
    ev(z, &[PP0, PP1, PP2, PP3, PP4]) / ev(z, &[1.0, QQ1, QQ2, QQ3, QQ4, QQ5])
}

fn erf_mid_ratio(x: f64) -> f64 {
    let s = x - 1.0;
    ev(s, &[PA0, PA1, PA2, PA3, PA4, PA5, PA6]) / ev(s, &[1.0, QA1, QA2, QA3, QA4, QA5, QA6])
}

/// `Erf(x)`.
pub fn erf(x: f64) -> f64 {
    const VERY_TINY: f64 = 2.848094538889218e-306;
    const SMALL: f64 = 1.0 / (1u64 << 28) as f64;
    if x.is_nan() {
        return f64::NAN;
    }
    if x.is_infinite() {
        return 1f64.copysign(x);
    }
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    if x < 0.84375 {
        let temp = if x < SMALL {
            if x < VERY_TINY {
                0.125 * fma(EFX8, x, 8.0 * x)
            } else {
                fma(EFX, x, x)
            }
        } else {
            fma(x, erf_small_ratio(x), x)
        };
        return if sign { -temp } else { temp };
    }
    if x < 1.25 {
        let pq = erf_mid_ratio(x);
        return if sign { -ERX - pq } else { ERX + pq };
    }
    if x >= 6.0 {
        return if sign { -1.0 } else { 1.0 };
    }
    let r = erf_tail(x);
    if sign { r / x - 1.0 } else { 1.0 - r / x }
}

/// `Erfc(x)`.
pub fn erfc(x: f64) -> f64 {
    const TINY: f64 = 1.0 / (1u64 << 56) as f64;
    if x.is_nan() {
        return f64::NAN;
    }
    if x.is_infinite() {
        return if x > 0.0 { 0.0 } else { 2.0 };
    }
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    if x < 0.84375 {
        let temp = if x < TINY {
            x
        } else {
            let y = erf_small_ratio(x);
            if x < 0.25 {
                fma(x, y, x)
            } else {
                0.5 + fma(x, y, x - 0.5)
            }
        };
        return if sign { 1.0 + temp } else { 1.0 - temp };
    }
    if x < 1.25 {
        let pq = erf_mid_ratio(x);
        return if sign {
            (1.0 + ERX) + pq
        } else {
            (1.0 - ERX) - pq
        };
    }
    if x < 28.0 {
        if sign && x > 6.0 {
            return 2.0;
        }
        let r = erf_tail(x);
        return if sign { 2.0 - r / x } else { r / x };
    }
    if sign { 2.0 } else { 0.0 }
}

/// `Erfinv(x)`.
pub fn erfinv(x: f64) -> f64 {
    if x.is_nan() || x <= -1.0 || x >= 1.0 {
        if x == -1.0 || x == 1.0 {
            return f64::INFINITY.copysign(x);
        }
        return f64::NAN;
    }
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    let ans = if x <= 0.85 {
        let r = fma(-(0.25 * x), x, 0.180625);
        let z1 = ev(
            r,
            &[
                INV_A0, INV_A1, INV_A2, INV_A3, INV_A4, INV_A5, INV_A6, INV_A7,
            ],
        );
        let z2 = ev(
            r,
            &[
                INV_B0, INV_B1, INV_B2, INV_B3, INV_B4, INV_B5, INV_B6, INV_B7,
            ],
        );
        (x * z1) / z2
    } else {
        let r = (LN_2 - log(1.0 - x)).sqrt();
        let (z1, z2) = if r <= 5.0 {
            let r = r - 1.6;
            (
                ev(
                    r,
                    &[
                        INV_C0, INV_C1, INV_C2, INV_C3, INV_C4, INV_C5, INV_C6, INV_C7,
                    ],
                ),
                ev(
                    r,
                    &[
                        INV_D0, INV_D1, INV_D2, INV_D3, INV_D4, INV_D5, INV_D6, INV_D7,
                    ],
                ),
            )
        } else {
            let r = r - 5.0;
            (
                ev(
                    r,
                    &[
                        INV_E0, INV_E1, INV_E2, INV_E3, INV_E4, INV_E5, INV_E6, INV_E7,
                    ],
                ),
                ev(
                    r,
                    &[
                        INV_F0, INV_F1, INV_F2, INV_F3, INV_F4, INV_F5, INV_F6, INV_F7,
                    ],
                ),
            )
        };
        z1 / z2
    };
    if sign { -ans } else { ans }
}

/// `Erfcinv(x)`.
pub fn erfcinv(x: f64) -> f64 {
    erfinv(1.0 - x)
}

fn is_odd_int(x: f64) -> bool {
    if x.abs() >= (1u64 << 53) as f64 {
        return false;
    }
    let (xi, xf) = modf(x);
    xf == 0.0 && (xi as i64) & 1 == 1
}

/// Go's `Pow`.
fn pow(x: f64, y: f64) -> f64 {
    if y == 0.0 || x == 1.0 {
        return 1.0;
    }
    if y == 1.0 {
        return x;
    }
    if x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 {
        return if y < 0.0 {
            if x.is_sign_negative() && is_odd_int(y) {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        } else if x.is_sign_negative() && is_odd_int(y) {
            x
        } else {
            0.0
        };
    }
    if y.is_infinite() {
        return if x == -1.0 {
            1.0
        } else if (x.abs() < 1.0) == (y > 0.0) {
            0.0
        } else {
            f64::INFINITY
        };
    }
    if x.is_infinite() {
        if x < 0.0 {
            return pow(1.0 / x, -y);
        }
        return if y < 0.0 { 0.0 } else { f64::INFINITY };
    }
    if y == 0.5 {
        return x.sqrt();
    }
    if y == -0.5 {
        return 1.0 / x.sqrt();
    }
    let (mut yi, mut yf) = modf(y.abs());
    if yf != 0.0 && x < 0.0 {
        return f64::NAN;
    }
    if yi >= 9.223372036854775808e18 {
        return if x == -1.0 {
            1.0
        } else if (x.abs() < 1.0) == (y > 0.0) {
            0.0
        } else {
            f64::INFINITY
        };
    }
    let mut a1 = 1.0;
    let mut ae = 0i64;
    if yf != 0.0 {
        if yf > 0.5 {
            yf -= 1.0;
            yi += 1.0;
        }
        a1 = exp(yf * log(x));
    }
    let (mut x1, mut xe) = frexp(x);
    let mut i = yi as i64;
    while i != 0 {
        if !(-(1 << 12)..=(1 << 12)).contains(&xe) {
            ae += xe;
            break;
        }
        if i & 1 == 1 {
            a1 *= x1;
            ae += xe;
        }
        x1 *= x1;
        xe <<= 1;
        if x1 < 0.5 {
            x1 += x1;
            xe -= 1;
        }
        i >>= 1;
    }
    if y < 0.0 {
        a1 = 1.0 / a1;
        ae = -ae;
    }
    ldexp(a1, ae)
}

fn stirling(x: f64) -> (f64, f64) {
    const SQRT_TWO_PI: f64 = 2.506628274631000502417;
    const MAX_STIRLING: f64 = 143.01608;
    if x > 200.0 {
        return (f64::INFINITY, 1.0);
    }
    let w = 1.0 / x;
    let w = fma(
        w,
        GAMS[1..].iter().fold(GAMS[0], |acc, &k| fma(acc, w, k)),
        1.0,
    );
    let mut y1 = exp(x);
    let mut y2 = 1.0;
    if x > MAX_STIRLING {
        let v = pow(x, fma(0.5, x, -0.25));
        (y1, y2) = (v, v / y1);
    } else {
        y1 = pow(x, x - 0.5) / y1;
    }
    (y1, SQRT_TWO_PI * w * y2)
}

/// `Gamma(x)`.
pub fn gamma(x: f64) -> f64 {
    const EULER: f64 = 0.57721566490153286060651209008240243104215933593992;
    if (x < 0.0 && modf(x).1 == 0.0) || x == f64::NEG_INFINITY || x.is_nan() {
        return f64::NAN;
    }
    if x == f64::INFINITY {
        return x;
    }
    if x == 0.0 {
        return f64::INFINITY.copysign(x);
    }
    let q = x.abs();
    let mut p = q.floor();
    if q > 33.0 {
        if x >= 0.0 {
            let (y1, y2) = stirling(x);
            return y1 * y2;
        }
        let signgam = if (p as i64) & 1 == 0 { -1.0 } else { 1.0 };
        let mut z = q - p;
        if z > 0.5 {
            p += 1.0;
            z = q - p;
        }
        z = q * sin(PI * z);
        if z == 0.0 {
            return f64::INFINITY * signgam;
        }
        let (sq1, sq2) = stirling(q);
        let absz = z.abs();
        let d = absz * sq1 * sq2;
        z = if d.is_infinite() {
            PI / absz / sq1 / sq2
        } else {
            PI / d
        };
        return signgam * z;
    }
    let mut x = x;
    let mut z = 1.0;
    while x >= 3.0 {
        x -= 1.0;
        z *= x;
    }
    let small = |x: f64, z: f64| {
        if x == 0.0 {
            f64::INFINITY
        } else {
            z / (fma(EULER, x, 1.0) * x)
        }
    };
    while x < 0.0 {
        if x > -1e-09 {
            return small(x, z);
        }
        z /= x;
        x += 1.0;
    }
    while x < 2.0 {
        if x < 1e-09 {
            return small(x, z);
        }
        z /= x;
        x += 1.0;
    }
    if x == 2.0 {
        return z;
    }
    x -= 2.0;
    let p = GAMP[1..].iter().fold(GAMP[0], |acc, &k| fma(acc, x, k));
    let q = GAMQ[1..].iter().fold(GAMQ[0], |acc, &k| fma(acc, x, k));
    z * p / q
}
