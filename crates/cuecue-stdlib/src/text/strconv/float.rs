//! `strconv.ParseFloat` and `strconv.FormatFloat` with Go's syntax and output formats. Decimal
//! digit generation (shortest and fixed precision, both correctly rounded) comes from Rust's
//! float formatting; the layout around the digits is a port of Go's `fmtEFG`, `fmtB` and `fmtX`.

use super::{RANGE, SYNTAX, num_error};
use crate::StdError;
use std::fmt::Write as _;

/// The format byte from a one-character string `fmt` argument.
pub fn float_format_from_str(s: &str) -> Result<u8, StdError> {
    match s.as_bytes() {
        [b] => Ok(*b),
        _ => Err(StdError::new("expected single character string")),
    }
}

/// The format byte from an integer `fmt` argument.
pub fn float_format_from_int(n: i64) -> Result<u8, StdError> {
    u8::try_from(n).map_err(|_| StdError::new(format!("format value {n} out of range [0, 255]")))
}

// ---------------------------------------------------------------------------------------------
// Parsing

/// `strconv.ParseFloat`: `bit_size` 32 rounds to `f32` precision; anything else means 64.
/// Overflow is a range error; `inf`, `infinity` and `nan` are accepted as in Go.
pub fn parse_float(s: &str, bit_size: i64) -> Result<f64, StdError> {
    let f32bits = bit_size == 32;
    let err = |reason| num_error("ParseFloat", s, reason);
    if let Some(v) = special(s) {
        return Ok(v);
    }
    let Some(r) = read_float(s) else {
        return Err(err(SYNTAX));
    };
    if r.len != s.len() {
        return Err(err(SYNTAX));
    }
    let v = if r.hex {
        atof_hex(&r, f32bits)
    } else {
        let clean: String = s.chars().filter(|&c| c != '_').collect();
        if f32bits {
            clean.parse::<f32>().map(f64::from)
        } else {
            clean.parse::<f64>()
        }
        .map_err(|_| err(SYNTAX))?
    };
    if v.is_infinite() {
        return Err(err(RANGE));
    }
    Ok(v)
}

/// Go's `special`: `±inf`, `±infinity`, `nan` (case-insensitive), whole-string only.
fn special(s: &str) -> Option<f64> {
    let l = s.to_ascii_lowercase();
    let (sign, rest) = match l.as_bytes().first()? {
        b'+' => (1.0, &l[1..]),
        b'-' => (-1.0, &l[1..]),
        _ => (1.0, &l[..]),
    };
    match rest {
        "inf" | "infinity" => Some(sign * f64::INFINITY),
        "nan" if rest.len() == l.len() => Some(f64::NAN),
        _ => None,
    }
}

struct ReadFloat {
    mantissa: u64,
    exp: i64,
    neg: bool,
    trunc: bool,
    hex: bool,
    len: usize,
}

/// Go's `readFloat`: the syntax check, plus the mantissa/exponent used for hex floats.
fn read_float(src: &str) -> Option<ReadFloat> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut neg = false;
    match b.first()? {
        b'+' => i += 1,
        b'-' => {
            i += 1;
            neg = true;
        }
        _ => {}
    }
    let (mut base, mut max_mant, mut exp_char, mut hex) = (10u64, 19, b'e', false);
    if i + 2 < b.len() && b[i] == b'0' && b[i + 1].eq_ignore_ascii_case(&b'x') {
        (base, max_mant, exp_char, hex) = (16, 16, b'p', true);
        i += 2;
    }
    let (mut underscores, mut sawdot, mut sawdigits) = (false, false, false);
    let (mut nd, mut nd_mant, mut dp) = (0i64, 0i64, 0i64);
    let (mut mantissa, mut trunc) = (0u64, false);
    while i < b.len() {
        let c = b[i];
        let lc = c.to_ascii_lowercase();
        if c == b'_' {
            underscores = true;
        } else if c == b'.' {
            if sawdot {
                break;
            }
            sawdot = true;
            dp = nd;
        } else if c.is_ascii_digit() || (base == 16 && (b'a'..=b'f').contains(&lc)) {
            sawdigits = true;
            if c == b'0' && nd == 0 {
                dp -= 1;
            } else {
                nd += 1;
                if nd_mant < max_mant {
                    let d = if c.is_ascii_digit() {
                        c - b'0'
                    } else {
                        lc - b'a' + 10
                    };
                    mantissa = mantissa * base + u64::from(d);
                    nd_mant += 1;
                } else if c != b'0' {
                    trunc = true;
                }
            }
        } else {
            break;
        }
        i += 1;
    }
    if !sawdigits {
        return None;
    }
    if !sawdot {
        dp = nd;
    }
    if hex {
        dp *= 4;
        nd_mant *= 4;
    }
    if i < b.len() && b[i].to_ascii_lowercase() == exp_char {
        i += 1;
        dp += read_exponent(b, &mut i, &mut underscores)?;
    } else if hex {
        return None;
    }
    let exp = if mantissa == 0 { 0 } else { dp - nd_mant };
    if underscores && !underscore_ok(&src[..i]) {
        return None;
    }
    Some(ReadFloat {
        mantissa,
        exp,
        neg,
        trunc,
        hex,
        len: i,
    })
}

/// The (signed, capped) decimal exponent after `e`/`p`, advancing `i` past it.
fn read_exponent(b: &[u8], i: &mut usize, underscores: &mut bool) -> Option<i64> {
    let mut esign = 1;
    match b.get(*i)? {
        b'+' => *i += 1,
        b'-' => {
            *i += 1;
            esign = -1;
        }
        _ => {}
    }
    if !b.get(*i)?.is_ascii_digit() {
        return None;
    }
    let mut e = 0i64;
    while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'_') {
        if b[*i] == b'_' {
            *underscores = true;
        } else if e < 10000 {
            e = e * 10 + i64::from(b[*i] - b'0');
        }
        *i += 1;
    }
    Some(e * esign)
}

/// Go's `underscoreOK`: underscores only between digits or after a base prefix.
fn underscore_ok(s: &str) -> bool {
    let mut b = s.as_bytes();
    if let [b'+' | b'-', rest @ ..] = b {
        b = rest;
    }
    let mut saw = b'^';
    let mut hex = false;
    if b.len() >= 2 && b[0] == b'0' && matches!(b[1].to_ascii_lowercase(), b'b' | b'o' | b'x') {
        saw = b'0';
        hex = b[1].eq_ignore_ascii_case(&b'x');
        b = &b[2..];
    }
    for &c in b {
        if c.is_ascii_digit() || (hex && c.is_ascii_hexdigit()) {
            saw = b'0';
        } else if c == b'_' {
            if saw != b'0' {
                return false;
            }
            saw = b'_';
        } else {
            if saw == b'_' {
                return false;
            }
            saw = b'!';
        }
    }
    saw != b'_'
}

/// Go's `atofHex`: round `mantissa * 2^exp` to the nearest float (ties to even).
fn atof_hex(r: &ReadFloat, f32bits: bool) -> f64 {
    let (mant_bits, exp_bits, bias): (u32, u32, i64) = if f32bits {
        (23, 8, -127)
    } else {
        (52, 11, -1023)
    };
    let max_exp = (1i64 << exp_bits) + bias - 2;
    let min_exp = bias + 1;
    let mut mantissa = r.mantissa;
    let mut exp = r.exp + i64::from(mant_bits);
    while mantissa != 0 && mantissa >> (mant_bits + 2) == 0 {
        mantissa <<= 1;
        exp -= 1;
    }
    if r.trunc {
        mantissa |= 1;
    }
    while mantissa >> (1 + mant_bits + 2) != 0 {
        mantissa = (mantissa >> 1) | (mantissa & 1);
        exp += 1;
    }
    while mantissa > 1 && exp < min_exp - 2 {
        mantissa = (mantissa >> 1) | (mantissa & 1);
        exp += 1;
    }
    let mut round = mantissa & 3;
    mantissa >>= 2;
    round |= mantissa & 1;
    exp += 2;
    if round == 3 {
        mantissa += 1;
        if mantissa == 1 << (1 + mant_bits) {
            mantissa >>= 1;
            exp += 1;
        }
    }
    if mantissa >> mant_bits == 0 {
        exp = bias;
    }
    let sign = if r.neg { -1.0 } else { 1.0 };
    if exp > max_exp {
        return sign * f64::INFINITY;
    }
    let field = u64::try_from(exp - bias).unwrap_or(0) & ((1 << exp_bits) - 1);
    let raw = (mantissa & ((1 << mant_bits) - 1)) | field << mant_bits;
    let v = if f32bits {
        f64::from(f32::from_bits(u32::try_from(raw).unwrap_or(0)))
    } else {
        f64::from_bits(raw)
    };
    sign * v
}

// ---------------------------------------------------------------------------------------------
// Formatting

/// `strconv.FormatFloat`: formats `f` with Go's `fmt` byte (`e E f g G b x X`; anything else
/// yields `%` + the byte) and precision (`-1` for the shortest representation).
pub fn format_float(value: f64, fmt: u8, prec: i64, bit_size: i64) -> Result<String, StdError> {
    let f32bits = match bit_size {
        32 => true,
        64 => false,
        _ => return Err(StdError::new("strconv: illegal FormatFloat bitSize")),
    };
    #[allow(clippy::cast_possible_truncation)] // Go's float32(f): round to nearest.
    let v = if f32bits {
        f64::from(value as f32)
    } else {
        value
    };
    if v.is_nan() {
        return Ok("NaN".to_owned());
    }
    if v.is_infinite() {
        return Ok(if v < 0.0 { "-Inf" } else { "+Inf" }.to_owned());
    }
    let neg = v.is_sign_negative();
    let (mant_bits, bias): (u32, i64) = if f32bits { (23, -127) } else { (52, -1023) };
    if matches!(fmt, b'b' | b'x' | b'X') {
        let (raw_exp, mut mant) = if f32bits {
            #[allow(clippy::cast_possible_truncation)]
            let b = (v as f32).to_bits();
            (i64::from(b >> 23 & 0xFF), u64::from(b & 0x7F_FFFF))
        } else {
            let b = v.to_bits();
            (
                i64::try_from(b >> 52 & 0x7FF).unwrap_or(0),
                b & ((1 << 52) - 1),
            )
        };
        let mut exp = raw_exp;
        if exp == 0 {
            exp += 1;
        } else {
            mant |= 1 << mant_bits;
        }
        exp += bias;
        let mut out = String::new();
        if fmt == b'b' {
            if neg {
                out.push('-');
            }
            let e = exp - i64::from(mant_bits);
            let _ = write!(out, "{mant}p{}{e}", if e >= 0 { "+" } else { "" });
        } else {
            fmt_x(&mut out, prec, fmt, neg, mant, exp, mant_bits);
        }
        return Ok(out);
    }
    let prec = isize::try_from(prec).unwrap_or(isize::MAX);
    let abs = v.abs();
    let (digits, dp, prec, shortest) = if abs == 0.0 {
        (Vec::new(), 0, prec, prec < 0)
    } else if prec < 0 {
        let (d, dp) = shortest_digits(abs, f32bits);
        let nd = d.len().cast_signed();
        let p = match fmt {
            b'e' | b'E' => (nd - 1).max(0),
            b'f' => (nd - dp).max(0),
            b'g' | b'G' => nd,
            _ => prec,
        };
        (d, dp, p, true)
    } else {
        let prec = if matches!(fmt, b'g' | b'G') && prec == 0 {
            1
        } else {
            prec
        };
        let (d, dp) = match fmt {
            b'e' | b'E' => sig_digits(abs, f32bits, prec.unsigned_abs() + 1),
            b'g' | b'G' => sig_digits(abs, f32bits, prec.unsigned_abs()),
            b'f' => fixed_digits(abs, f32bits, prec.unsigned_abs()),
            _ => (Vec::new(), 0),
        };
        (d, dp, prec, false)
    };
    let mut out = String::new();
    fmt_efg(&mut out, neg, &digits, dp, prec, fmt, shortest);
    Ok(out)
}

/// Splits Rust's `{:e}` output (`d.ddde±x`) into significant digits (no trailing zeros) and
/// Go's decimal point position.
fn split_exp(s: &str) -> (Vec<u8>, isize) {
    let (m, e) = s.split_once('e').unwrap_or((s, "0"));
    let mut d: Vec<u8> = m.bytes().filter(u8::is_ascii_digit).collect();
    while d.last() == Some(&b'0') {
        d.pop();
    }
    let e: isize = e.parse().unwrap_or(0);
    if d.is_empty() { (d, 0) } else { (d, e + 1) }
}

#[allow(clippy::cast_possible_truncation)]
fn shortest_digits(a: f64, f32bits: bool) -> (Vec<u8>, isize) {
    split_exp(&if f32bits {
        format!("{:e}", a as f32)
    } else {
        format!("{a:e}")
    })
}

/// `n` significant digits, correctly rounded (ties to even).
#[allow(clippy::cast_possible_truncation)]
fn sig_digits(a: f64, f32bits: bool, n: usize) -> (Vec<u8>, isize) {
    let p = n.saturating_sub(1);
    split_exp(&if f32bits {
        format!("{:.p$e}", a as f32)
    } else {
        format!("{a:.p$e}")
    })
}

/// Digits rounded to `prec` places after the decimal point.
#[allow(clippy::cast_possible_truncation)]
fn fixed_digits(a: f64, f32bits: bool, prec: usize) -> (Vec<u8>, isize) {
    let s = if f32bits {
        format!("{:.prec$}", a as f32)
    } else {
        format!("{a:.prec$}")
    };
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut d: Vec<u8> = int.bytes().chain(frac.bytes()).collect();
    let mut dp = int.len().cast_signed();
    let lead = d.iter().take_while(|&&c| c == b'0').count();
    d.drain(..lead);
    dp -= lead.cast_signed();
    while d.last() == Some(&b'0') {
        d.pop();
    }
    if d.is_empty() { (d, 0) } else { (d, dp) }
}

fn push_n(out: &mut String, c: char, n: isize) {
    for _ in 0..n.max(0) {
        out.push(c);
    }
}

/// Go's `fmtEFG`.
fn fmt_efg(out: &mut String, neg: bool, s: &[u8], dp: isize, prec: isize, fmt: u8, shortest: bool) {
    let nd = s.len().cast_signed();
    let (mut fmt, mut prec) = (fmt, prec);
    if fmt == b'g' || fmt == b'G' {
        let mut eprec = prec;
        if eprec > nd && nd >= dp {
            eprec = nd;
        }
        if shortest {
            eprec = 6;
        }
        let exp = dp - 1;
        if exp < -4 || exp >= eprec {
            prec = prec.min(nd) - 1;
            fmt = fmt + b'e' - b'g';
        } else {
            if prec > dp {
                prec = nd;
            }
            prec = (prec - dp).max(0);
            fmt = b'f';
        }
    }
    let digit = |i: isize| char::from(s[i.unsigned_abs()]);
    match fmt {
        b'e' | b'E' => {
            if neg {
                out.push('-');
            }
            out.push(if nd == 0 { '0' } else { digit(0) });
            if prec > 0 {
                out.push('.');
                let m = nd.min(prec + 1);
                for i in 1..m {
                    out.push(digit(i));
                }
                push_n(out, '0', prec + 1 - m.max(1));
            }
            out.push(char::from(fmt));
            let exp = if nd == 0 { 0 } else { dp - 1 };
            out.push(if exp < 0 { '-' } else { '+' });
            let exp = exp.unsigned_abs();
            if exp < 10 {
                out.push('0');
            }
            out.push_str(&exp.to_string());
        }
        b'f' => {
            if neg {
                out.push('-');
            }
            if dp > 0 {
                let m = nd.min(dp);
                for i in 0..m {
                    out.push(digit(i));
                }
                push_n(out, '0', dp - m);
            } else {
                out.push('0');
            }
            if prec > 0 {
                out.push('.');
                let lz = prec.min((-dp).max(0));
                let off = dp + lz;
                let m = (prec - lz).min((nd - off).max(0));
                push_n(out, '0', lz);
                for i in 0..m {
                    out.push(digit(off + i));
                }
                push_n(out, '0', prec - lz - m);
            }
        }
        _ => {
            out.push('%');
            out.push(char::from(fmt));
        }
    }
}

/// Go's `fmtX`: hexadecimal mantissa and binary exponent.
fn fmt_x(out: &mut String, prec: i64, fmt: u8, neg: bool, mant: u64, exp: i64, mant_bits: u32) {
    let (mut mant, mut exp) = (mant, if mant == 0 { 0 } else { exp });
    mant <<= 60 - mant_bits;
    while mant != 0 && mant & (1 << 60) == 0 {
        mant <<= 1;
        exp -= 1;
    }
    if (0..15).contains(&prec) {
        let shift = u32::try_from(prec * 4).unwrap_or(0);
        let extra = (mant << shift) & ((1 << 60) - 1);
        mant >>= 60 - shift;
        if extra | (mant & 1) > 1 << 59 {
            mant += 1;
        }
        mant <<= 60 - shift;
        if mant & (1 << 61) != 0 {
            mant >>= 1;
            exp += 1;
        }
    }
    let hex: &[u8; 16] = if fmt == b'X' {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    if neg {
        out.push('-');
    }
    out.push('0');
    out.push(char::from(fmt));
    out.push(if (mant >> 60) & 1 == 1 { '1' } else { '0' });
    mant <<= 4;
    let nibble = |m: &mut u64| {
        let c = char::from(hex[usize::try_from((*m >> 60) & 15).unwrap_or(0)]);
        *m <<= 4;
        c
    };
    if prec < 0 && mant != 0 {
        out.push('.');
        while mant != 0 {
            out.push(nibble(&mut mant));
        }
    } else if prec > 0 {
        out.push('.');
        for _ in 0..prec {
            out.push(nibble(&mut mant));
        }
    }
    out.push(if fmt == b'X' { 'P' } else { 'p' });
    out.push(if exp < 0 { '-' } else { '+' });
    let exp = exp.unsigned_abs();
    if exp < 10 {
        out.push('0');
    }
    out.push_str(&exp.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let f = |v, c, p, b| format_float(v, c, p, b).unwrap_or_default();
        assert_eq!(f(0.1, b'b', -1, 64), "7205759403792794p-56");
        assert_eq!(f(0.1, b'x', -1, 64), "0x1.999999999999ap-04");
        assert_eq!(f(1e21, b'g', -1, 64), "1e+21");
        assert_eq!(f(1.5, b'z', -1, 64), "%z");
        assert_eq!(f(123_456.0, b'g', 3, 64), "1.23e+05");
        assert_eq!(f(0.000_012_5, b'f', 3, 64), "0.000");
        assert_eq!(f(2.5, b'e', 0, 64), "2e+00");
    }

    #[test]
    fn parses() {
        assert_eq!(parse_float("0x1p-2", 64), Ok(0.25));
        assert_eq!(parse_float("1_000.5", 64), Ok(1000.5));
        assert!(parse_float("1__0", 64).is_err());
        assert_eq!(parse_float("0x_1p0", 64), Ok(1.0));
        assert!(parse_float("1e400", 64).is_err());
        assert_eq!(parse_float("1e-400", 64), Ok(0.0));
        assert_eq!(parse_float("-Inf", 64), Ok(f64::NEG_INFINITY));
    }
}
