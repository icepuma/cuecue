//! Random-input differential test of the float64 `math` functions against Go 1.27.4 on
//! darwin/arm64: `oracle/math_random.txt` holds per-function digests written by
//! `oracle/mathrand/main.go`, which draws the same inputs. On a mismatch, set
//! `MATHRAND_DUMP=<Name>` to print `index -> result` lines and diff them against
//! `go run . -dump <Name>`.
#![allow(
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap
)]

use cuecue_stdlib::math;

const SAMPLES: usize = 20000;
const FNV_OFFSET: u64 = 14_695_981_039_346_656_037;
const FNV_PRIME: u64 = 1_099_511_628_211;

type Unary = (&'static str, fn(f64) -> f64);
type Binary = (&'static str, fn(f64, f64) -> f64);

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn float(&mut self) -> f64 {
        let m = self.next();
        let e = match m % 4 {
            0 => return f64::from_bits(self.next()),
            1 => self.next() % 61 + 1023 - 30,
            _ => self.next() % 9 + 1023 - 3,
        };
        f64::from_bits((m >> 63) << 63 | e << 52 | self.next() >> 12)
    }

    fn int(&mut self, n: u64, lo: i64) -> i64 {
        (self.next() % n) as i64 + lo
    }
}

fn canon(x: f64) -> u64 {
    if x.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        x.to_bits()
    }
}

fn digest(name: &str, mut f: impl FnMut(&mut Rng) -> u64) -> String {
    let seed = name.bytes().fold(FNV_OFFSET, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(FNV_PRIME)
    });
    let dump = std::env::var("MATHRAND_DUMP").is_ok_and(|d| d == name);
    let mut r = Rng(seed);
    let mut h = FNV_OFFSET;
    for i in 0..SAMPLES {
        let out = f(&mut r);
        if dump {
            println!("{i} -> {out:#018x}");
        }
        for b in out.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(FNV_PRIME);
        }
    }
    format!("{name} {h:016x}")
}

#[test]
fn math_random() {
    let unary: [Unary; 25] = [
        ("Acos", math::acos),
        ("Acosh", math::acosh),
        ("Asin", math::asin),
        ("Asinh", math::asinh),
        ("Atan", math::atan),
        ("Atanh", math::atanh),
        ("Cos", math::cos),
        ("Cosh", math::cosh),
        ("Erf", math::erf),
        ("Erfc", math::erfc),
        ("Erfcinv", math::erfcinv),
        ("Erfinv", math::erfinv),
        ("Expm1", math::expm1),
        ("Gamma", math::gamma),
        ("J0", math::j0),
        ("J1", math::j1),
        ("Log1p", math::log1p),
        ("Logb", math::logb),
        ("Sin", math::sin),
        ("Sinh", math::sinh),
        ("Sqrt", math::sqrt),
        ("Tan", math::tan),
        ("Tanh", math::tanh),
        ("Y0", math::y0),
        ("Y1", math::y1),
    ];
    let binary: [Binary; 4] = [
        ("Atan2", math::atan2),
        ("Hypot", math::hypot),
        ("Mod", math::modulo),
        ("Remainder", math::remainder),
    ];
    let mut got = Vec::new();
    for (name, f) in unary {
        got.push(digest(name, |r| canon(f(r.float()))));
    }
    for (name, f) in binary {
        got.push(digest(name, |r| {
            let (x, y) = (r.float(), r.float());
            canon(f(x, y))
        }));
    }
    got.push(digest("Ilogb", |r| math::ilogb(r.float()).cast_unsigned()));
    got.push(digest("Jn", |r| {
        let n = r.int(81, -20);
        canon(math::jn(n, r.float()))
    }));
    got.push(digest("Yn", |r| {
        let n = r.int(81, -20);
        canon(math::yn(n, r.float()))
    }));
    got.push(digest("Ldexp", |r| {
        let x = r.float();
        canon(math::ldexp(x, r.int(2200, -1100)))
    }));
    let want = include_str!("oracle/math_random.txt");
    let bad: Vec<_> = got
        .iter()
        .zip(want.lines())
        .filter(|(g, w)| g != w)
        .collect();
    assert_eq!(got.len(), want.lines().count());
    assert!(
        bad.is_empty(),
        "math functions differing from Go on random inputs: {bad:?}"
    );
}

#[test]
fn negative_zero_is_preserved() {
    let fs: [Unary; 7] = [
        ("Sinh", math::sinh),
        ("Asinh", math::asinh),
        ("Atanh", math::atanh),
        ("Erf", math::erf),
        ("Erfinv", math::erfinv),
        ("Sin", math::sin),
        ("Tan", math::tan),
    ];
    for (name, f) in fs {
        assert!(f(-0.0).is_sign_negative(), "{name}(-0)");
    }
    assert!(math::remainder(-4.0, 2.0).is_sign_negative());
}
