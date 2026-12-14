//! `strconv.ParseNumber`: a CUE number literal (`0x1F`, `1_000`, `1.5Ki`, `1e3`) to its value.
//! A port of `cue/literal.ParseNum` plus `NumInfo.Decimal`.

use super::{num_error, quote};
use crate::StdError;
use dashu_int::ops::UnsignedAbs;
use dashu_int::{IBig, UBig};

/// apd's exponent limit.
const MAX_EXPONENT: i64 = 100_000;

struct Scan<'a> {
    src: &'a [u8],
    p: usize,
    ch: u8,
    buf: Vec<u8>,
    base: u32,
    mul: Option<(u32, usize)>,
    err: Option<String>,
}

impl Scan<'_> {
    fn next(&mut self) -> bool {
        let Some(&c) = self.src.get(self.p) else {
            self.ch = 0;
            return false;
        };
        self.ch = c;
        self.p += 1;
        if c == 0 {
            self.err = Some("illegal character NUL".to_owned());
        }
        if c == b'.' {
            if self.buf.is_empty() || self.buf == b"-" {
                self.buf.push(b'0');
            }
            self.buf.push(b'.');
        }
        true
    }

    fn digit_val(c: u8) -> u32 {
        match c {
            b'0'..=b'9' => u32::from(c - b'0'),
            b'_' => 0,
            b'a'..=b'f' => u32::from(c - b'a' + 10),
            b'A'..=b'F' => u32::from(c - b'A' + 10),
            _ => 16,
        }
    }

    fn scan_mantissa(&mut self, base: u32) -> bool {
        let (mut has_digit, mut last) = (false, 0u8);
        while Self::digit_val(self.ch) < base {
            if last == b'_' && self.ch == b'_' {
                self.err = Some("illegal '_' in number".to_owned());
            }
            if self.ch != b'_' {
                self.buf.push(self.ch);
                has_digit = true;
            }
            last = self.ch;
            self.next();
        }
        if last == b'_' {
            self.err = Some("illegal '_' in number".to_owned());
        }
        has_digit
    }

    fn scan_number(&mut self, seen_dot: bool, q: &str) -> Result<(), String> {
        self.base = 10;
        if seen_dot {
            if !self.scan_mantissa(10) {
                return Err(format!("illegal fraction {q}"));
            }
            return self.exponent(q);
        }
        if self.ch == b'0' {
            self.next();
            let prefixed = match self.ch {
                b'x' | b'X' => Some((16, "hexadecimal")),
                b'b' => Some((2, "binary")),
                b'o' => Some((8, "octal")),
                _ => None,
            };
            if let Some((base, name)) = prefixed {
                self.base = base;
                self.next();
                if !self.scan_mantissa(base) {
                    return Err(format!("illegal {name} number {q}"));
                }
                return self.exit(q);
            }
            let seen = self.scan_mantissa(10);
            if !seen && self.ch != b'.' {
                self.buf.push(b'0');
            }
            if matches!(self.ch, b'e' | b'E' | b'.') {
                return self.fraction(q);
            }
            if seen {
                return Err(format!("illegal integer number {q}"));
            }
            if self.ch != 0 {
                if matches!(self.ch, b'K' | b'M' | b'G' | b'T' | b'P') {
                    return self.exponent(q);
                }
                return Err(format!("illegal number {q}"));
            }
            return self.exit(q);
        }
        if !self.scan_mantissa(10) {
            return Err(format!("illegal number start {q}"));
        }
        self.fraction(q)
    }

    fn fraction(&mut self, q: &str) -> Result<(), String> {
        if self.ch == b'.' {
            self.next();
            self.scan_mantissa(10);
        }
        self.exponent(q)
    }

    fn exponent(&mut self, q: &str) -> Result<(), String> {
        match self.ch {
            b'K' | b'M' | b'G' | b'T' | b'P' => {
                let power = match self.ch {
                    b'K' => 1,
                    b'M' => 2,
                    b'G' => 3,
                    b'T' => 4,
                    _ => 5,
                };
                self.next();
                let unit = if self.ch == b'i' {
                    self.next();
                    1024
                } else {
                    1000
                };
                self.mul = Some((unit, power));
                if self.ch != 0 {
                    return Err(format!("illegal trailing characters in number {q}"));
                }
                return self.decimal().map(|_| ());
            }
            b'e' | b'E' => {
                self.next();
                self.buf.push(b'e');
                if matches!(self.ch, b'-' | b'+') {
                    self.buf.push(self.ch);
                    self.next();
                }
                if !self.scan_mantissa(10) {
                    return Err(format!("illegal exponent {q}"));
                }
            }
            _ => {}
        }
        self.exit(q)
    }

    fn exit(&self, q: &str) -> Result<(), String> {
        if self.ch != 0 {
            return Err(format!("illegal number {q}"));
        }
        Ok(())
    }

    /// `NumInfo.decimal`: the value as `coeff * 10^exp`.
    fn decimal(&self) -> Result<(IBig, i64), String> {
        let (neg, digits) = match self.buf.split_first() {
            Some((b'-', rest)) => (true, rest),
            _ => (false, &self.buf[..]),
        };
        let (coeff, exp) = if self.base == 10 {
            let text = String::from_utf8_lossy(digits);
            let (mant, e) = text.split_once('e').unwrap_or((&text, "0"));
            let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
            let all: String = int.chars().chain(frac.chars()).collect();
            let coeff = UBig::from_str_radix(&all, 10).unwrap_or(UBig::ZERO);
            let exp = e
                .parse::<i64>()
                .ok()
                .and_then(|e| e.checked_sub(i64::try_from(frac.len()).ok()?))
                .filter(|e| e.abs() <= MAX_EXPONENT);
            match exp {
                Some(exp) => (coeff, exp),
                None if coeff == UBig::ZERO => (coeff, 0),
                None => {
                    let src = String::from_utf8_lossy(self.src);
                    return Err(format!("exponent out of range in number {}", quote(&src)));
                }
            }
        } else {
            let text = String::from_utf8_lossy(digits);
            (
                UBig::from_str_radix(&text, self.base).unwrap_or(UBig::ZERO),
                0,
            )
        };
        let mut coeff = IBig::from(coeff);
        if neg {
            coeff = -coeff;
        }
        let mut exp = exp;
        if let Some((unit, power)) = self.mul {
            coeff *= IBig::from(unit).pow(power);
            if exp < 0 {
                let scale = IBig::from(10).pow(usize::try_from(-exp).unwrap_or(0));
                if &coeff % &scale != IBig::ZERO {
                    return Err("number cannot be represented as int".to_owned());
                }
                coeff /= scale;
                exp = 0;
            }
        }
        Ok((coeff, exp))
    }
}

/// `strconv.ParseNumber`: returns the value as CUE number text (an integer if the value is
/// integral, otherwise the decimal with its original precision, e.g. `"1.50"`).
pub fn parse_number(s: &str) -> Result<String, StdError> {
    let q = quote(s);
    let fail = |m: String| num_error("ParseNumber", s, &m);
    let mut n = Scan {
        src: s.as_bytes(),
        p: 0,
        ch: 0,
        buf: Vec::new(),
        base: 10,
        mul: None,
        err: None,
    };
    if !n.next() {
        return Err(fail(format!("invalid number {q}")));
    }
    match n.ch {
        b'-' => {
            n.buf.push(b'-');
            n.next();
        }
        b'+' => {
            n.next();
        }
        _ => {}
    }
    let mut seen_dot = false;
    if n.ch == b'.' {
        n.next();
        seen_dot = true;
    }
    n.scan_number(seen_dot, &q).map_err(fail)?;
    if let Some(e) = n.err.take() {
        return Err(fail(e));
    }
    if n.p < s.len() {
        return Err(fail(format!("invalid number {q}")));
    }
    let (coeff, exp) = n.decimal().map_err(fail)?;
    Ok(decimal_text(&coeff, exp))
}

/// CUE's rendering of a decimal: integral values in plain integer form, others as apd's
/// to-scientific-string.
fn decimal_text(coeff: &IBig, exp: i64) -> String {
    let neg = *coeff < IBig::ZERO;
    let digits = coeff.unsigned_abs().to_string();
    let sign = if neg { "-" } else { "" };
    if *coeff == IBig::ZERO {
        return "0".to_owned();
    }
    let nd = i64::try_from(digits.len()).unwrap_or(i64::MAX);
    let trailing = i64::try_from(digits.len() - digits.trim_end_matches('0').len()).unwrap_or(0);
    if exp >= 0 {
        let zeros = "0".repeat(usize::try_from(exp).unwrap_or(0));
        return format!("{sign}{digits}{zeros}");
    }
    if -exp <= trailing {
        let keep = digits.len() - usize::try_from(-exp).unwrap_or(0);
        return format!("{sign}{}", &digits[..keep]);
    }
    let adjusted = exp + nd - 1;
    if adjusted >= -6 {
        let point = nd + exp;
        if point > 0 {
            let (a, b) = digits.split_at(usize::try_from(point).unwrap_or(0));
            return format!("{sign}{a}.{b}");
        }
        let zeros = "0".repeat(usize::try_from(-point).unwrap_or(0));
        return format!("{sign}0.{zeros}{digits}");
    }
    let (a, b) = digits.split_at(1);
    let dot = if b.is_empty() { "" } else { "." };
    format!("{sign}{a}{dot}{b}E{adjusted}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        let p = |s| parse_number(s).unwrap_or_default();
        assert_eq!(p("1.5Ki"), "1536");
        assert_eq!(p("1.50"), "1.50");
        assert_eq!(p("100.0"), "100");
        assert_eq!(p("1e-3"), "0.001");
        assert_eq!(p("0x1F"), "31");
        assert!(parse_number(" 5").is_err());
    }
}
