//! Bessel functions `J0`, `Y0`, `J1`, `Y1`, `Jn`, `Yn` (Go's FreeBSD-derived ports).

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
use super::trig::{cos, sincos};
use super::{fma, log};
use std::f64::consts::{FRAC_2_PI, FRAC_2_SQRT_PI};

/// Go's constant `1 / SqrtPi`, rounded once.
const INV_SQRT_PI: f64 = FRAC_2_SQRT_PI / 2.0;
const TWO129: f64 = 6.80564733841876926926749214863536422912e38;
const TWO302: f64 = 8.148143905337944e90;

/// `c[0] + z*(c[1] + z*(… + z*c[n]))`, fused at every step.
fn ev(z: f64, c: &[f64]) -> f64 {
    let (last, rest) = c.split_last().unwrap_or((&0.0, &[]));
    rest.iter().rev().fold(*last, |acc, &k| fma(z, acc, k))
}

/// `1 + z*(q[0] + … + z*q[n])`.
fn ev1(z: f64, q: &[f64]) -> f64 {
    fma(z, ev(z, q), 1.0)
}

/// The asymptotic tables for `x >= 2`, chosen by range.
fn pick<'a, A, B>(x: f64, t: [(&'a A, &'a B); 4]) -> (&'a A, &'a B) {
    if x >= 8.0 {
        t[0]
    } else if x >= 4.5454 {
        t[1]
    } else if x >= 2.8571 {
        t[2]
    } else {
        t[3]
    }
}

fn pzero(x: f64) -> f64 {
    let (p, q) = pick(
        x,
        [
            (&P0R8, &P0S8),
            (&P0R5, &P0S5),
            (&P0R3, &P0S3),
            (&P0R2, &P0S2),
        ],
    );
    let z = 1.0 / (x * x);
    1.0 + ev(z, p) / ev1(z, q)
}

fn qzero(x: f64) -> f64 {
    let (p, q) = pick(
        x,
        [
            (&Q0R8, &Q0S8),
            (&Q0R5, &Q0S5),
            (&Q0R3, &Q0S3),
            (&Q0R2, &Q0S2),
        ],
    );
    let z = 1.0 / (x * x);
    (-0.125 + ev(z, p) / ev1(z, q)) / x
}

fn pone(x: f64) -> f64 {
    let (p, q) = pick(
        x,
        [
            (&P1R8, &P1S8),
            (&P1R5, &P1S5),
            (&P1R3, &P1S3),
            (&P1R2, &P1S2),
        ],
    );
    let z = 1.0 / (x * x);
    1.0 + ev(z, p) / ev1(z, q)
}

fn qone(x: f64) -> f64 {
    let (p, q) = pick(
        x,
        [
            (&Q1R8, &Q1S8),
            (&Q1R5, &Q1S5),
            (&Q1R3, &Q1S3),
            (&Q1R2, &Q1S2),
        ],
    );
    let z = 1.0 / (x * x);
    (0.375 + ev(z, p) / ev1(z, q)) / x
}

/// The `(ss, cc)` pair of order zero for `x >= 2`.
fn order0(x: f64) -> (f64, f64) {
    let (s, c) = sincos(x);
    let (mut ss, mut cc) = (s - c, s + c);
    if x < f64::MAX / 2.0 {
        let z = -cos(x + x);
        if s * c < 0.0 {
            cc = z / ss;
        } else {
            ss = z / cc;
        }
    }
    (ss, cc)
}

/// The `(ss, cc)` pair of order one for `x >= 2`.
fn order1(x: f64) -> (f64, f64) {
    let (s, c) = sincos(x);
    let (mut ss, mut cc) = (-s - c, s - c);
    if x < f64::MAX / 2.0 {
        let z = cos(x + x);
        if s * c > 0.0 {
            cc = z / ss;
        } else {
            ss = z / cc;
        }
    }
    (ss, cc)
}

/// `J0(x)`.
pub fn j0(x: f64) -> f64 {
    const TWO_M27: f64 = 1.0 / (1u64 << 27) as f64;
    const TWO_M13: f64 = 1.0 / (1u64 << 13) as f64;
    const R: [f64; 4] = [
        1.56249999999999947958e-02,
        -1.89979294238854721751e-04,
        1.82954049532700665670e-06,
        -4.61832688532103189199e-09,
    ];
    const S: [f64; 4] = [
        1.56191029464890010492e-02,
        1.16926784663337450260e-04,
        5.13546550207318111446e-07,
        1.16614003333790000205e-09,
    ];
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return 0.0;
    }
    if x == 0.0 {
        return 1.0;
    }
    let x = x.abs();
    if x >= 2.0 {
        let (ss, cc) = order0(x);
        if x > TWO129 {
            return INV_SQRT_PI * cc / x.sqrt();
        }
        let (u, v) = (pzero(x), qzero(x));
        return INV_SQRT_PI * fma(-v, ss, u * cc) / x.sqrt();
    }
    if x < TWO_M13 {
        if x < TWO_M27 {
            return 1.0;
        }
        return fma(-(0.25 * x), x, 1.0);
    }
    let z = x * x;
    let r = z * ev(z, &R);
    let s = ev1(z, &S);
    if x < 1.0 {
        return fma(z, -0.25 + r / s, 1.0);
    }
    let u = 0.5 * x;
    fma(z, r / s, (1.0 + u) * (1.0 - u))
}

/// `Y0(x)`.
pub fn y0(x: f64) -> f64 {
    const TWO_M27: f64 = 1.0 / (1u64 << 27) as f64;
    const U: [f64; 7] = [
        -7.38042951086872317523e-02,
        1.76666452509181115538e-01,
        -1.38185671945596898896e-02,
        3.47453432093683650238e-04,
        -3.81407053724364161125e-06,
        1.95590137035022920206e-08,
        -3.98205194132103398453e-11,
    ];
    const V: [f64; 4] = [
        1.27304834834123699328e-02,
        7.60068627350353253702e-05,
        2.59150851840457805467e-07,
        4.41110311332675467403e-10,
    ];
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x.is_infinite() {
        return 0.0;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x >= 2.0 {
        let (ss, cc) = order0(x);
        if x > TWO129 {
            return INV_SQRT_PI * ss / x.sqrt();
        }
        let (u, v) = (pzero(x), qzero(x));
        return INV_SQRT_PI * fma(v, cc, u * ss) / x.sqrt();
    }
    if x <= TWO_M27 {
        return fma(FRAC_2_PI, log(x), U[0]);
    }
    let z = x * x;
    let u = ev(z, &U);
    let v = ev1(z, &V);
    fma(FRAC_2_PI * j0(x), log(x), u / v)
}

/// `J1(x)`.
pub fn j1(x: f64) -> f64 {
    const TWO_M27: f64 = 1.0 / (1u64 << 27) as f64;
    const R: [f64; 4] = [
        -6.25000000000000000000e-02,
        1.40705666955189706048e-03,
        -1.59955631084035597520e-05,
        4.96727999609584448412e-08,
    ];
    const S: [f64; 5] = [
        1.91537599538363460805e-02,
        1.85946785588630915560e-04,
        1.17718464042623683263e-06,
        5.04636257076217042715e-09,
        1.23542274426137913908e-11,
    ];
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() || x == 0.0 {
        return 0.0;
    }
    let sign = x < 0.0;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    let z = if x >= 2.0 {
        let (ss, cc) = order1(x);
        if x > TWO129 {
            INV_SQRT_PI * cc / x.sqrt()
        } else {
            let (u, v) = (pone(x), qone(x));
            INV_SQRT_PI * fma(-v, ss, u * cc) / x.sqrt()
        }
    } else if x < TWO_M27 {
        return 0.5 * x;
    } else {
        let z = x * x;
        let r = z * ev(z, &R) * x;
        let s = ev1(z, &S);
        fma(0.5, x, r / s)
    };
    if sign { -z } else { z }
}

/// `Y1(x)`.
pub fn y1(x: f64) -> f64 {
    const TWO_M54: f64 = 1.0 / (1u64 << 54) as f64;
    const U: [f64; 5] = [
        -1.96057090646238940668e-01,
        5.04438716639811282616e-02,
        -1.91256895875763547298e-03,
        2.35252600561610495928e-05,
        -9.19099158039878874504e-08,
    ];
    const V: [f64; 5] = [
        1.99167318236649903973e-02,
        2.02552581025135171496e-04,
        1.35608801097516229404e-06,
        6.22741452364621501295e-09,
        1.66559246207992079114e-11,
    ];
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x.is_infinite() {
        return 0.0;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x >= 2.0 {
        let (ss, cc) = order1(x);
        if x > TWO129 {
            return INV_SQRT_PI * ss / x.sqrt();
        }
        let (u, v) = (pone(x), qone(x));
        return INV_SQRT_PI * fma(u, ss, v * cc) / x.sqrt();
    }
    if x <= TWO_M54 {
        return -FRAC_2_PI / x;
    }
    let z = x * x;
    let u = ev(z, &U);
    let v = ev1(z, &V);
    fma(x, u / v, FRAC_2_PI * fma(j1(x), log(x), -(1.0 / x)))
}

/// `Jn(n, x)`.
pub fn jn(n: i64, x: f64) -> f64 {
    const TWO_M29: f64 = 1.0 / (1u64 << 29) as f64;
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return 0.0;
    }
    if n == 0 {
        return j0(x);
    }
    if x == 0.0 {
        return 0.0;
    }
    let (n, x) = if n < 0 {
        (n.wrapping_neg(), -x)
    } else {
        (n, x)
    };
    if n == 1 {
        return j1(x);
    }
    let sign = x < 0.0 && n & 1 == 1;
    let x = if x < 0.0 { -x } else { x }; // Go negates, keeping -0
    let b = if n as f64 <= x {
        if x >= TWO302 {
            let (s, c) = sincos(x);
            let temp = match n & 3 {
                0 => c + s,
                1 => -c + s,
                2 => -c - s,
                _ => c - s,
            };
            INV_SQRT_PI * temp / x.sqrt()
        } else {
            let (mut a, mut b) = (j0(x), j1(x));
            for i in 1..n {
                (a, b) = (b, fma(b, (i + i) as f64 / x, -a));
            }
            b
        }
    } else if x < TWO_M29 {
        if n > 33 {
            0.0
        } else {
            let temp = x * 0.5;
            let mut b = temp;
            let mut a = 1.0;
            for i in 2..=n {
                a *= i as f64;
                b *= temp;
            }
            b / a
        }
    } else {
        let w = (n + n) as f64 / x;
        let h = 2.0 / x;
        let mut q0 = w;
        let mut z = w + h;
        let mut q1 = fma(w, z, -1.0);
        let mut k = 1;
        while q1 < 1e9 {
            k += 1;
            z += h;
            (q0, q1) = (q1, fma(z, q1, -q0));
        }
        let m = n + n;
        let mut t = 0.0;
        let mut i = 2 * (n + k);
        while i >= m {
            t = 1.0 / (i as f64 / x - t);
            i -= 2;
        }
        let mut a = t;
        let mut b = 1.0;
        let nf = n as f64;
        let v = 2.0 / x;
        let tmp = nf * log((v * nf).abs());
        for i in (1..n).rev() {
            let di = (i + i) as f64;
            (a, b) = (b, b * di / x - a);
            if tmp >= 7.09782712893383973096e+02 && b > 1e100 {
                a /= b;
                t /= b;
                b = 1.0;
            }
        }
        t * j0(x) / b
    };
    if sign { -b } else { b }
}

/// `Yn(n, x)`.
pub fn yn(n: i64, x: f64) -> f64 {
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x.is_infinite() {
        return 0.0;
    }
    if n == 0 {
        return y0(x);
    }
    if x == 0.0 {
        return if n < 0 && n & 1 == 1 {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        };
    }
    let sign = n < 0 && n & 1 == 1;
    let n = n.wrapping_abs();
    if n == 1 {
        return if sign { -y1(x) } else { y1(x) };
    }
    let b = if x >= TWO302 {
        let (s, c) = sincos(x);
        let temp = match n & 3 {
            0 => s - c,
            1 => -s - c,
            2 => -s + c,
            _ => s + c,
        };
        INV_SQRT_PI * temp / x.sqrt()
    } else {
        let (mut a, mut b) = (y0(x), y1(x));
        let mut i = 1;
        while i < n && b != f64::NEG_INFINITY {
            (a, b) = (b, fma((i + i) as f64 / x, b, -a));
            i += 1;
        }
        b
    };
    if sign { -b } else { b }
}
