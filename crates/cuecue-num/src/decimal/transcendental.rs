//! Roots, logarithms, exponentials and powers, ported from apd (`context.go`, `loop.go`,
//! `const.go`). The iteration counts, working precisions and rounding modes are apd's, since
//! they decide the last digits of the results.

use super::arith::Out;
use super::{Decimal, Form, consts};
use crate::condition::{Condition, NumError, Res};
use crate::context::{Context, MAX_EXPONENT, Rounding};
use dashu_int::UBig;
use dashu_int::ops::BitTest;
use std::sync::OnceLock;

/// apd's `ErrDecimal`: runs operations until the first error, accumulating conditions.
struct Ed {
    ctx: Context,
    flags: Condition,
    err: Option<NumError>,
}

impl Ed {
    fn new(ctx: Context) -> Self {
        Self {
            ctx,
            flags: Condition::NONE,
            err: None,
        }
    }

    fn err(&mut self) -> Option<NumError> {
        if self.err.is_none()
            && let Err(e) = self.ctx.go_error(self.flags)
        {
            self.err = Some(e);
        }
        self.err.clone()
    }

    fn update(&mut self, d: &mut Decimal, r: Out) {
        match r {
            Ok((v, c)) => {
                *d = v;
                self.flags |= c;
            }
            Err(e) => self.err = Some(e),
        }
    }

    fn result(&mut self) -> Res {
        match self.err() {
            Some(e) => Err(e),
            None => Ok(self.flags),
        }
    }
}

/// `d = op(args)` through an [`Ed`], skipped after an error. The arguments are evaluated before
/// `d` is assigned, so `d` may appear among them as in apd's `ed.Mul(&z, &z, &y)`.
macro_rules! ed {
    ($ed:ident, $d:expr, $op:ident($($a:expr),*)) => {
        if $ed.err().is_none() {
            let r = $ed.ctx.$op($($a),*);
            $ed.update(&mut $d, r);
        }
    };
}

/// apd's `loop`: decides when an iteration has converged.
struct Loop {
    ctx: Context,
    name: &'static str,
    arg: Decimal,
    precision: i32,
    max_iterations: u64,
    i: u64,
    prev_z: Decimal,
}

impl Loop {
    fn new(ctx: Context, name: &'static str, arg: &Decimal, precision: u32) -> Self {
        Self {
            ctx,
            name,
            arg: arg.clone(),
            precision: precision.cast_signed(),
            max_iterations: 10 + u64::from(precision),
            i: 0,
            prev_z: Decimal::default(),
        }
    }

    fn done(&mut self, z: &Decimal) -> Res<bool> {
        let (mut delta, _) = self.ctx.sub(&self.prev_z, z)?;
        match delta.sign() {
            0 => return Ok(true),
            s if s < 0 => delta = delta.neg(),
            _ => {}
        }
        #[allow(clippy::cast_possible_truncation)] // digits of a rounded result
        let exp = -self.precision + z.num_digits() as i32 + z.exponent;
        let eps = Decimal::from_parts(false, UBig::ONE, exp);
        if delta.compare(&eps).is_le() {
            return Ok(true);
        }
        self.i += 1;
        if self.i == self.max_iterations {
            return Err(NumError::msg(format!(
                "{} {}: did not converge after {} iterations; prev,last result {},{} delta {} precision: {}",
                self.name, self.arg, self.max_iterations, z, self.prev_z, delta, self.precision
            )));
        }
        self.prev_z = z.clone();
        Ok(false)
    }
}

/// A constant with many digits, rounded on demand (apd's `constWithPrecision`).
struct Const {
    digits: &'static str,
    vals: OnceLock<(Decimal, Vec<Decimal>)>,
}

impl Const {
    const fn new(digits: &'static str) -> Self {
        Self {
            digits,
            vals: OnceLock::new(),
        }
    }

    /// The constant rounded half up to at least `precision` digits.
    fn get(&self, precision: u32) -> &Decimal {
        let (unrounded, vals) = self.vals.get_or_init(|| {
            let s = self.digits;
            let (int, frac) = s.split_once('.').unwrap_or((s, ""));
            let digits = format!("{int}{frac}");
            let digits = digits.trim_start_matches('0');
            let exp = -i32::try_from(frac.len()).unwrap_or(0);
            let from =
                |d: &str, e: i32| Decimal::from_parts(false, d.parse().unwrap_or_default(), e);
            let mut vals = Vec::new();
            let mut p = 1usize;
            while p < s.len() {
                let (d, e) = round_digits_half_up(digits, exp, p);
                vals.push(from(&d, e));
                p *= 2;
            }
            (from(digits, exp), vals)
        });
        let mut i = 0usize;
        let mut p = precision;
        if p > 1 {
            p -= 1;
            i += 1;
        }
        while p >= 16 {
            p /= 16;
            i += 4;
        }
        while p >= 2 {
            p /= 2;
            i += 1;
        }
        vals.get(i).unwrap_or(unrounded)
    }
}

fn round_digits_half_up(digits: &str, mut exp: i32, precision: usize) -> (String, i32) {
    if digits.len() <= precision {
        return (digits.to_owned(), exp);
    }
    exp += i32::try_from(digits.len() - precision).unwrap_or(0);
    let round_up = digits.as_bytes()[precision] >= b'5';
    let mut b = digits.as_bytes()[..precision].to_vec();
    if round_up {
        let mut i = b.len();
        while i > 0 && b[i - 1] == b'9' {
            b[i - 1] = b'0';
            i -= 1;
        }
        if i > 0 {
            b[i - 1] += 1;
        } else {
            b[0] = b'1';
            exp += 1;
        }
    }
    (String::from_utf8(b).unwrap_or_default(), exp)
}

static LN10: Const = Const::new(consts::LN10);
static INV_LN10: Const = Const::new(consts::INV_LN10);

fn dec(coeff: i64, exp: i32) -> Decimal {
    Decimal::new(coeff, exp)
}

fn cbrt_const(i: usize) -> &'static Decimal {
    static C: OnceLock<[Decimal; 3]> = OnceLock::new();
    &C.get_or_init(|| {
        [
            "-0.46946116".parse().unwrap_or_default(),
            "1.072302".parse().unwrap_or_default(),
            "0.3812513".parse().unwrap_or_default(),
        ]
    })[i]
}

impl Context {
    /// apd's `rootSpecials`.
    fn root_specials(&self, x: &Decimal, factor: i32) -> Option<Out> {
        if let Some(r) = self.nan_result(x, None) {
            return Some(r);
        }
        if x.form == Form::Infinite {
            if x.negative {
                return Some(self.finish(Decimal::nan(), Condition::INVALID_OPERATION));
            }
            return Some(Ok((Decimal::infinity(false), Condition::NONE)));
        }
        match x.sign() {
            -1 if factor % 2 == 0 => {
                Some(self.finish(Decimal::nan(), Condition::INVALID_OPERATION))
            }
            0 => {
                let mut d = x.clone();
                let mut e = x.exponent / factor;
                if x.exponent % factor != 0 && x.exponent < 0 {
                    e -= 1;
                }
                let mut res = Condition::NONE;
                if e < self.etiny() {
                    e = self.etiny();
                    res = Condition::CLAMPED;
                } else if e > self.max_exponent {
                    e = self.max_exponent;
                    res = Condition::CLAMPED;
                }
                d.exponent = e;
                Some(self.finish(d, res))
            }
            _ => None,
        }
    }

    /// The square root of `x`, rounded half even (apd's `Sqrt`).
    pub fn sqrt(&self, x: &Decimal) -> Out {
        if let Some(r) = self.root_specials(x, 2) {
            return r;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let nd = x.num_digits() as u32;
        let workp = (self.precision + 1).max(nd).max(7);
        let mut f = x.clone();
        let nd = x.num_digits();
        let mut e = nd + i64::from(x.exponent);
        #[allow(clippy::cast_possible_truncation)]
        {
            f.exponent = -nd as i32;
        }
        let mut ed = Ed::new(self.with_precision(workp).with_rounding(Rounding::HalfEven));
        let mut approx;
        if e % 2 == 0 {
            approx = dec(819, -3);
            ed!(ed, approx, mul(&approx, &f));
            ed!(ed, approx, add(&approx, &dec(259, -3)));
        } else {
            f.exponent -= 1;
            e += 1;
            approx = dec(259, -2);
            ed!(ed, approx, mul(&approx, &f));
            ed!(ed, approx, add(&approx, &dec(819, -4)));
        }
        let half = dec(5, -1);
        let mut p = 3u32;
        let maxp = workp + 5;
        let mut tmp = Decimal::default();
        while p != maxp {
            p = (2 * p - 2).min(maxp);
            ed.ctx.precision = p;
            ed!(ed, tmp, quo(&f, &approx));
            ed!(ed, tmp, add(&tmp, &approx));
            ed!(ed, approx, mul(&tmp, &half));
        }
        if let Some(err) = ed.err() {
            return Err(err);
        }
        let mut d = approx;
        #[allow(clippy::cast_possible_truncation)]
        {
            d.exponent += (e / 2) as i32;
        }
        let nc = self.with_rounding(Rounding::HalfEven);
        let res = nc.round_in_place(&mut d);
        nc.finish(d, res)
    }

    /// The cube root of `x` (apd's `Cbrt`).
    pub fn cbrt(&self, x: &Decimal) -> Out {
        if let Some(r) = self.root_specials(x, 3) {
            return r;
        }
        let ax = x.abs();
        let mut z = ax.clone();
        let neg = x.negative;
        let nc = Self::APD_BASE.with_precision(self.precision * 2 + 2);
        let mut ed = Ed::new(nc);
        let mut exp8 = 0;
        let one_eighth = dec(125, -3);
        let eight = dec(8, 0);
        while z.compare(&one_eighth).is_lt() {
            exp8 -= 1;
            ed!(ed, z, mul(&z, &eight));
        }
        while z.compare(&Decimal::one()).is_gt() {
            exp8 += 1;
            ed!(ed, z, mul(&z, &one_eighth));
        }
        let mut z0 = z.clone();
        ed!(ed, z, mul(&z, cbrt_const(0)));
        ed!(ed, z, add(&z, cbrt_const(1)));
        ed!(ed, z, mul(&z, &z0));
        ed!(ed, z, add(&z, cbrt_const(2)));
        let (half, two, three) = (dec(5, -1), dec(2, 0), dec(3, 0));
        while exp8 < 0 {
            ed!(ed, z, mul(&z, &half));
            exp8 += 1;
        }
        while exp8 > 0 {
            ed!(ed, z, mul(&z, &two));
            exp8 -= 1;
        }
        let mut lp = Loop::new(nc, "cbrt", &z, self.precision + 1);
        loop {
            z0 = z.clone();
            ed!(ed, z, mul(&z, &z0));
            ed!(ed, z, quo(&ax, &z));
            ed!(ed, z, add(&z, &z0));
            ed!(ed, z, add(&z, &z0));
            ed!(ed, z, quo(&z, &three));
            if let Some(err) = ed.err() {
                return Err(err);
            }
            if lp.done(&z)? {
                break;
            }
        }
        let mut d = z.clone();
        let res = self.round_in_place(&mut d);
        let res = self.go_error(res);
        d.negative = neg;
        // An exact cube root raises no conditions.
        ed!(ed, z, mul(&d, &d));
        ed!(ed, z, mul(&z, &d));
        if let Some(err) = ed.err() {
            return Err(err);
        }
        if x.compare(&z).is_eq() {
            return Ok((d, Condition::NONE));
        }
        res.map(|c| (d, c))
    }

    /// apd's `logSpecials`.
    fn log_specials(&self, x: &Decimal) -> Option<Out> {
        if let Some(r) = self.nan_result(x, None) {
            return Some(r);
        }
        if x.sign() < 0 {
            return Some(self.finish(Decimal::nan(), Condition::INVALID_OPERATION));
        }
        if x.form == Form::Infinite {
            return Some(Ok((Decimal::infinity(false), Condition::NONE)));
        }
        if x.compare(&Decimal::zero()).is_eq() {
            return Some(Ok((Decimal::infinity(true), Condition::NONE)));
        }
        if x.compare(&Decimal::one()).is_eq() {
            return Some(Ok((Decimal::zero(), Condition::NONE)));
        }
        None
    }

    /// The natural logarithm of `x` (apd's `Ln`).
    pub fn ln(&self, x: &Decimal) -> Out {
        if let Some(r) = self.log_specials(x) {
            return r;
        }
        let p = self.precision + 2;
        let nc = self.with_precision(p).with_rounding(Rounding::HalfEven);
        let mut ed = Ed::new(nc);
        let (mut tmp1, mut tmp2, mut tmp3, mut tmp4) = (
            Decimal::default(),
            Decimal::default(),
            Decimal::default(),
            Decimal::default(),
        );
        let mut res_adjust = Decimal::default();
        let mut z = x.clone();
        ed!(ed, tmp1, sub(&z, &Decimal::one()));
        let tenth = dec(1, -1);
        let mut use_power_series = false;
        if tmp1.abs().compare(&tenth).is_le() {
            use_power_series = true;
        } else {
            #[allow(clippy::cast_possible_truncation)]
            let exp_delta = z.num_digits() as i32 + z.exponent;
            z.exponent -= exp_delta;
            res_adjust = dec(i64::from(exp_delta), 0);
            ed!(ed, res_adjust, mul(&res_adjust, LN10.get(p)));
            ed!(ed, tmp1, sub(&z, &Decimal::one()));
            if tmp1.abs().compare(&tenth).is_le() {
                use_power_series = true;
            } else {
                let zf = z
                    .to_f64()
                    .ok_or_else(|| NumError::msg("ln: float conversion"))?;
                tmp1 = Decimal::from_f64(go_log(zf));
            }
        }
        if use_power_series {
            ed!(ed, tmp3, add(&tmp1, &dec(2, 0)));
            ed!(ed, tmp2, quo(&tmp1, &tmp3));
            ed!(ed, tmp3, add(&tmp2, &tmp2));
            tmp1 = tmp3.clone();
            let eps = Decimal::from_parts(false, UBig::ONE, -p.cast_signed());
            let mut n = 1i64;
            loop {
                ed!(ed, tmp3, mul(&tmp3, &tmp2));
                ed!(ed, tmp3, mul(&tmp3, &tmp2));
                tmp4 = dec(2 * n + 1, 0);
                ed!(ed, tmp4, quo(&tmp3, &tmp4));
                ed!(ed, tmp1, add(&tmp1, &tmp4));
                tmp4 = tmp4.abs();
                if tmp4.compare(&eps).is_le() || ed.err.is_some() {
                    break;
                }
                n += 1;
            }
        } else {
            let mut lp = Loop::new(nc, "ln", x, self.precision + 1);
            loop {
                ed!(ed, tmp2, exp(&tmp1));
                ed!(ed, tmp3, sub(&tmp2, &z));
                ed!(ed, tmp3, add(&tmp3, &tmp3));
                ed!(ed, tmp4, add(&tmp2, &z));
                ed!(ed, tmp2, quo(&tmp3, &tmp4));
                ed!(ed, tmp1, sub(&tmp1, &tmp2));
                if lp.done(&tmp1)? {
                    break;
                }
                if let Some(err) = ed.err() {
                    return Err(err);
                }
            }
        }
        ed!(ed, tmp1, add(&tmp1, &res_adjust));
        if let Some(err) = ed.err() {
            return Err(err);
        }
        let res = self.round_in_place(&mut tmp1) | Condition::INEXACT;
        self.finish(tmp1, res)
    }

    /// The base-10 logarithm of `x` (apd's `Log10`).
    pub fn log10(&self, x: &Decimal) -> Out {
        if let Some(r) = self.log_specials(x) {
            return r;
        }
        let nc = Self::APD_BASE
            .with_precision(self.precision + 2)
            .with_rounding(Rounding::HalfEven);
        let (z, _) = nc.ln(x).map_err(|e| NumError::msg(format!("ln: {e}")))?;
        let nc = nc.with_precision(self.precision);
        let (d, qr) = nc.mul(&z, INV_LN10.get(self.precision + 2))?;
        let res = Condition::INEXACT | qr;
        self.finish(d, res)
    }

    /// `e^x` (apd's `Exp`).
    pub fn exp(&self, x: &Decimal) -> Out {
        if let Some(r) = self.nan_result(x, None) {
            return r;
        }
        if x.form == Form::Infinite {
            let d = if x.negative {
                Decimal::zero()
            } else {
                Decimal::infinity(false)
            };
            return Ok((d, Condition::NONE));
        }
        if x.is_zero() {
            return Ok((Decimal::one(), Condition::NONE));
        }
        if self.precision == 0 {
            return Err(NumError::msg(
                "Context may not have 0 Precision for this operation",
            ));
        }
        let mut res = Condition::INEXACT | Condition::ROUNDED;
        let mut cp = self.precision;
        let tmp1 = x.abs();
        if let Some(f) = tmp1.to_f64() {
            let ncp = f / 23.0;
            if ncp > f64::from(cp) && ncp < 1000.0 {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    cp = ncp.ceil() as u32;
                }
            }
        }
        if tmp1.compare(&dec(i64::from(cp) * 23, 0)).is_gt() {
            res |= Condition::OVERFLOW;
            let d = if x.sign() < 0 {
                res = res.negate_overflow() | Condition::CLAMPED;
                Decimal::from_parts(false, UBig::ZERO, self.etiny())
            } else {
                Decimal::infinity(false)
            };
            return self.finish(d, res);
        }
        if tmp1.compare(&dec(9, -cp.cast_signed() - 1)).is_le() {
            return self.finish(Decimal::one(), res);
        }
        #[allow(clippy::cast_possible_truncation)]
        let t = (x.exponent + x.num_digits() as i32).max(0);
        let k = Decimal::from_parts(false, UBig::ONE, t);
        let mut nc = self.with_precision(cp).with_rounding(Rounding::HalfEven);
        let (r, _) = nc
            .quo(x, &k)
            .map_err(|e| NumError::msg(format!("Quo: {e}")))?;
        let ra = r.abs();
        let p = i64::from(cp) + i64::from(t) + 2;
        let rf = ra
            .to_f64()
            .ok_or_else(|| NumError::msg("r.Float64: out of range"))?;
        #[allow(clippy::cast_precision_loss)]
        let pf = p as f64;
        let nf = (go_fmsub(1.435, pf, 1.182) / go_log10(pf / rf)).ceil();
        if nf > 1000.0 || nf.is_nan() {
            return Err(NumError::msg("too many iterations"));
        }
        #[allow(clippy::cast_possible_truncation)]
        let n = nf as i64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            nc.precision = p as u32;
        }
        let mut ed = Ed::new(nc);
        let mut sum = Decimal::one();
        let mut tmp = Decimal::default();
        let mut i = n - 1;
        while i > 0 {
            ed!(ed, tmp, quo(&r, &dec(i, 0)));
            ed!(ed, sum, mul(&tmp, &sum));
            ed!(ed, sum, add(&sum, &Decimal::one()));
            i -= 1;
        }
        if ed.err().is_some() {
            // apd compares against a stale nil error here and so reports success, leaving its
            // destination untouched; that is a zero for every caller.
            return Ok((Decimal::default(), Condition::NONE));
        }
        if i64::from(t) > i64::from(MAX_EXPONENT) {
            return Err(NumError::msg("ki: exponent out of range"));
        }
        let ki = super::pow10(i64::from(t)).into_owned();
        let (mut d, ires) = nc
            .integer_power(&sum, false, &ki)
            .map_err(|e| NumError::msg(format!("integer power: {e}")))?;
        res |= ires;
        nc.precision = self.precision;
        res |= nc.round_in_place(&mut d);
        self.finish(d, res)
    }

    /// `x^y` for an integer `y = ±mag` (apd's `integerPower`).
    fn integer_power(&self, x: &Decimal, neg: bool, mag: &UBig) -> Res<(Decimal, Condition)> {
        let mut b = mag.clone();
        let mut n = x.clone();
        let mut z = Decimal::one();
        let mut ed = Ed::new(*self);
        while !b.is_zero() {
            if b.bit(0) {
                ed!(ed, z, mul(&z, &n));
            }
            b >>= 1;
            if !b.is_zero() {
                ed!(ed, n, mul(&n, &n));
            }
            if let Some(err) = ed.err() {
                return Err(err);
            }
        }
        if neg {
            ed!(ed, z, quo(&Decimal::one(), &z));
        }
        let flags = ed.result()?;
        Ok((z, flags))
    }

    /// `x^y` (apd's `Pow`).
    pub fn pow(&self, x: &Decimal, y: &Decimal) -> Out {
        if let Some(r) = self.nan_result(x, Some(y)) {
            return r;
        }
        let (integ, frac) = y.modf();
        let y_is_int = frac.is_zero();
        let neg = x.negative
            && y.form == Form::Finite
            && y_is_int
            && integ.coeff.bit(0)
            && integ.exponent == 0;
        if x.form == Form::Infinite {
            let mut res = Condition::NONE;
            let mut d = if y.sign() == 0 {
                Decimal::one()
            } else if x.negative && (y.form == Form::Infinite || !y_is_int) {
                res = Condition::INVALID_OPERATION;
                Decimal::nan()
            } else if y.negative {
                Decimal::zero()
            } else {
                Decimal::infinity(false)
            };
            d.negative = neg;
            return self.finish(d, res);
        }
        let xs = x.sign();
        let ys = y.sign();
        if xs == 0 {
            let mut res = Condition::NONE;
            let mut d = match ys {
                0 => {
                    res = Condition::INVALID_OPERATION;
                    Decimal::nan()
                }
                1 => Decimal::zero(),
                _ => Decimal::infinity(false),
            };
            d.negative = neg;
            return self.finish(d, res);
        }
        if ys == 0 {
            return Ok((Decimal::one(), Condition::NONE));
        }
        if xs < 0 && !y_is_int {
            return self.finish(Decimal::nan(), Condition::INVALID_OPERATION);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let p = self.precision.max(x.num_digits() as u32) + 4 + 6;
        let nc = Self::APD_BASE.with_precision(p);
        let (integ, mut res) = self.quantize(&integ, 0);
        let (z, nres) = nc.integer_power(x, integ.negative, &integ.coeff)?;
        res |= nres;
        if y_is_int {
            let mut d = z;
            res |= self.round_in_place(&mut d);
            return self.finish(d, res);
        }
        let mut ed = Ed::new(nc);
        let mut tmp = Decimal::default();
        ed!(ed, tmp, abs(x));
        ed!(ed, tmp, ln(&tmp));
        ed!(ed, tmp, mul(&tmp, &frac));
        ed!(ed, tmp, exp(&tmp));
        ed!(ed, tmp, mul(&z, &tmp));
        if let Some(err) = ed.err() {
            return Err(err);
        }
        let mut d = tmp;
        res |= self.round_in_place(&mut d);
        d.negative = neg;
        res |= Condition::INEXACT;
        self.finish(d, res)
    }
}

impl Decimal {
    /// The nearest `f64` (apd's `Float64`, via Go's `strconv.ParseFloat`). Values beyond the
    /// `f64` range are an error, as in Go.
    pub fn to_f64(&self) -> Option<f64> {
        match self.form {
            Form::Finite => {
                let f: f64 = self.to_string().parse().ok()?;
                (!f.is_infinite()).then_some(f)
            }
            Form::Infinite => Some(if self.negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }),
            Form::NaN | Form::NaNSignaling => Some(f64::NAN),
        }
    }

    /// The shortest decimal that rounds to `f` (apd's `SetFloat64`).
    pub fn from_f64(f: f64) -> Self {
        if f.is_nan() {
            return Self::nan();
        }
        if f.is_infinite() {
            return Self::infinity(f < 0.0);
        }
        format!("{f:E}").parse().unwrap_or_default()
    }
}

// Go's float64 helpers, as compiled for arm64, where the Go compiler fuses a multiply followed by
// an add or subtract into one FMA instruction. Results feed iteration counts and first estimates.

/// `a*b - c` as Go computes it.
fn go_fmsub(a: f64, b: f64, c: f64) -> f64 {
    a.mul_add(b, -c)
}

/// Go's `math.Log10`.
fn go_log10(x: f64) -> f64 {
    go_log(x) * std::f64::consts::LOG10_E
}

#[allow(clippy::excessive_precision)] // Go's constants, verbatim
/// Go's `math.Log` (the portable implementation, from FreeBSD's `e_log.c`).
fn go_log(x: f64) -> f64 {
    const LN2_HI: f64 = 6.931_471_803_691_238_164_90e-01;
    const LN2_LO: f64 = 1.908_214_929_270_587_700_02e-10;
    const L1: f64 = 6.666_666_666_666_735_130e-01;
    const L2: f64 = 3.999_999_999_940_941_908e-01;
    const L3: f64 = 2.857_142_874_366_239_149e-01;
    const L4: f64 = 2.222_219_843_214_978_396e-01;
    const L5: f64 = 1.818_357_216_161_805_012e-01;
    const L6: f64 = 1.531_383_769_920_937_332e-01;
    const L7: f64 = 1.479_819_860_511_658_591e-01;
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
    if f1 < std::f64::consts::SQRT_2 / 2.0 {
        f1 *= 2.0;
        ki -= 1;
    }
    let f = f1 - 1.0;
    let k = f64::from(ki);
    let s = f / (2.0 + f);
    let s2 = s * s;
    let s4 = s2 * s2;
    // The fusions below are those of Go 1.27's arm64 code for `math.log` (from objdump).
    let t2 = s4 * s4.mul_add(s4.mul_add(L6, L4), L2);
    let r = s2.mul_add(s4.mul_add(s4.mul_add(s4.mul_add(L7, L5), L3), L1), t2);
    let half_f = 0.5 * f;
    let hfsq_r = half_f.mul_add(f, r);
    let inner = s.mul_add(hfsq_r, k * LN2_LO);
    let a = half_f.mul_add(f, -inner) - f;
    k.mul_add(LN2_HI, -a)
}

/// Go's `math.Frexp`: `x = frac × 2^exp` with `frac` in `[½, 1)`.
fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || x.is_infinite() || x.is_nan() {
        return (x, 0);
    }
    let (mut x, mut exp) = (x, 0);
    if x.abs() < f64::MIN_POSITIVE {
        x *= 4_503_599_627_370_496.0; // 2^52
        exp = -52;
    }
    let bits = x.to_bits();
    #[allow(clippy::cast_possible_truncation)]
    {
        exp += ((bits >> 52) & 0x7ff) as i32 - 1022;
    }
    let bits = (bits & !(0x7ff << 52)) | (1022 << 52);
    (f64::from_bits(bits), exp)
}
