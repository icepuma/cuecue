//! CUE number literals (a port of `cue/literal/num.go`).
//!
//! Accepts the text of an `INT` or `FLOAT` token, e.g. from a `cuecue-syntax` span: decimal,
//! `0x`/`0o`/`0b` integers, `_` separators, fractions, exponents and the SI multipliers
//! `K M G T P` (powers of 1000) and `Ki Mi Gi Ti Pi` (powers of 1024). A leading `-` or `+` is
//! also accepted, as in Go's `literal.ParseNum`.

use crate::condition::NumError;
use crate::context::Context;
use crate::decimal::Decimal;
use crate::decimal::parse_digits;
use crate::num::{Num, NumKind};
use dashu_int::UBig;

/// Parses a number literal. A literal keeps every digit however wide: `1.000` is a float with
/// three fractional digits and `0x1_0000_0000_0000_0000` a 65-bit int.
pub fn parse_literal(src: &str) -> Result<Num, NumError> {
    scan_literal(src)?.decimal()
}

/// Convert a number as the CUE compiler does for source and decoded data.
///
/// # Errors
///
/// Reports a syntax error separately from a decimal conversion error.
pub fn compile_literal(src: &str) -> Result<Num, String> {
    scan_literal(src)
        .map_err(|e| format!("parse error: {e}"))?
        .decimal()
        .map_err(|e| format!("error converting number to decimal: {e}"))
}

/// A scanned number literal, not yet converted: Go's `NumInfo` after `ParseNum`.
#[derive(Debug)]
pub struct NumLit<'a> {
    info: Info,
    src: &'a str,
    /// The digits to convert, when they differ from `src`.
    buf: Option<String>,
}

/// Scans a number literal: Go's `literal.ParseNum`. Syntax errors are reported here; range
/// errors only by [`NumLit::decimal`].
pub fn scan_literal(src: &str) -> Result<NumLit<'_>, NumError> {
    if let Some(kind) = plain_decimal(src) {
        let info = Info {
            base: 10,
            is_float: kind == NumKind::Float,
            mul: None,
        };
        return Ok(NumLit {
            info,
            src,
            buf: None,
        });
    }
    let mut p = Scanner {
        src: src.as_bytes(),
        pos: 0,
        ch: 0,
        buf: String::new(),
        err: None,
    };
    let info = p.scan(src)?;
    // Like Go, separator and NUL errors are reported only if scanning found nothing worse.
    if let Some(e) = p.err {
        return Err(e);
    }
    Ok(NumLit {
        info,
        src,
        buf: Some(p.buf),
    })
}

impl NumLit<'_> {
    /// Whether CUE classifies this literal as a float, before decimal conversion.
    /// A multiplier such as `1.5K` gives an integer.
    #[must_use]
    pub fn is_float(&self) -> bool {
        self.info.is_float
    }

    /// Converts the literal to a number: Go's `NumInfo.Decimal`.
    pub fn decimal(&self) -> Result<Num, NumError> {
        self.info
            .to_num(self.buf.as_deref().unwrap_or(self.src), self.src)
    }
}

/// The kind of `src` if it is a plain decimal literal (`123`, `1.50`, `.5`, `1e-3`) that apd can
/// parse as is: no sign, separator, prefix or multiplier, and no leading zero on an integer.
fn plain_decimal(src: &str) -> Option<NumKind> {
    let b = src.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i - start
    };
    let int = digits(&mut i);
    let mut float = false;
    let mut frac = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        float = true;
        frac = digits(&mut i);
    }
    if int + frac == 0 {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        float = true;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return None;
        }
    }
    if i != b.len() || (!float && int > 1 && b[0] == b'0') {
        return None;
    }
    Some(if float { NumKind::Float } else { NumKind::Int })
}

struct Scanner<'a> {
    src: &'a [u8],
    pos: usize,
    /// The current character; 0 at the end.
    ch: u8,
    /// The canonical digits: sign, digits, `.` and `e±exp`, without separators.
    buf: String,
    err: Option<NumError>,
}

#[derive(Clone, Copy, Debug)]
struct Info {
    base: u32,
    is_float: bool,
    /// `(power, binary)` for an SI multiplier.
    mul: Option<(u32, bool)>,
}

fn err(msg: &str, src: &str) -> NumError {
    NumError::msg(format!("{msg} {src:?}"))
}

impl Scanner<'_> {
    fn next(&mut self) -> bool {
        let Some(&c) = self.src.get(self.pos) else {
            self.ch = 0;
            return false;
        };
        self.ch = c;
        self.pos += 1;
        if c == 0 {
            self.err = Some(NumError::msg("illegal character NUL"));
        }
        if c == b'.' {
            if self.buf.is_empty() || self.buf == "-" {
                self.buf.push('0');
            }
            self.buf.push('.');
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
        let mut has_digit = false;
        let mut last = 0u8;
        while Self::digit_val(self.ch) < base {
            if last == b'_' && self.ch == b'_' {
                self.err = Some(NumError::msg("illegal '_' in number"));
            }
            if self.ch != b'_' {
                self.buf.push(char::from(self.ch));
                has_digit = true;
            }
            last = self.ch;
            self.next();
        }
        if last == b'_' {
            self.err = Some(NumError::msg("illegal '_' in number"));
        }
        has_digit
    }

    fn scan(&mut self, src: &str) -> Result<Info, NumError> {
        if !self.next() {
            return Err(err("invalid number", src));
        }
        match self.ch {
            b'-' => {
                self.buf.push('-');
                self.next();
            }
            b'+' => {
                self.next();
            }
            _ => {}
        }
        let mut info = Info {
            base: 10,
            is_float: false,
            mul: None,
        };
        if self.ch == b'.' {
            self.next();
            info.is_float = true;
            if !self.scan_mantissa(10) {
                return Err(err("illegal fraction", src));
            }
            self.exponent(&mut info, src)?;
        } else if self.ch == b'0' {
            self.next();
            match self.ch {
                b'x' | b'X' | b'b' | b'o' => {
                    info.base = match self.ch {
                        b'b' => 2,
                        b'o' => 8,
                        _ => 16,
                    };
                    self.next();
                    if !self.scan_mantissa(info.base) {
                        let what = match info.base {
                            2 => "illegal binary number",
                            8 => "illegal octal number",
                            _ => "illegal hexadecimal number",
                        };
                        return Err(err(what, src));
                    }
                }
                _ => {
                    let seen_digits = self.scan_mantissa(10);
                    if !seen_digits && self.ch != b'.' {
                        self.buf.push('0');
                    }
                    if matches!(self.ch, b'e' | b'E' | b'.') {
                        self.fraction(&mut info, src)?;
                        return Ok(info);
                    }
                    if seen_digits {
                        return Err(err("illegal integer number", src));
                    }
                    if self.ch != 0 {
                        if matches!(self.ch, b'K' | b'M' | b'G' | b'T' | b'P') {
                            self.exponent(&mut info, src)?;
                            return Ok(info);
                        }
                        return Err(err("illegal number", src));
                    }
                }
            }
        } else {
            if !self.scan_mantissa(10) {
                return Err(err("illegal number start", src));
            }
            self.fraction(&mut info, src)?;
            return Ok(info);
        }
        if self.ch != 0 {
            return Err(err("illegal number", src));
        }
        Ok(info)
    }

    fn fraction(&mut self, info: &mut Info, src: &str) -> Result<(), NumError> {
        if self.ch == b'.' {
            info.is_float = true;
            self.next();
            self.scan_mantissa(10);
        }
        self.exponent(info, src)
    }

    fn exponent(&mut self, info: &mut Info, src: &str) -> Result<(), NumError> {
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
                let binary = self.ch == b'i';
                if binary {
                    self.next();
                }
                if self.ch != 0 {
                    return Err(err("illegal trailing characters in number", src));
                }
                info.mul = Some((power, binary));
                info.is_float = false;
                // Go checks the value here, so its error wins over the end-of-input check.
                return info.to_num(&self.buf, src).map(|_| ());
            }
            b'e' | b'E' => {
                info.is_float = true;
                self.next();
                self.buf.push('e');
                if matches!(self.ch, b'-' | b'+') {
                    self.buf.push(char::from(self.ch));
                    self.next();
                }
                if !self.scan_mantissa(10) {
                    return Err(err("illegal exponent", src));
                }
            }
            _ => {}
        }
        if self.ch != 0 {
            return Err(err("illegal number", src));
        }
        Ok(())
    }
}

impl Info {
    /// Go's `NumInfo.decimal`, plus the kind.
    fn to_num(self, buf: &str, src: &str) -> Result<Num, NumError> {
        let kind = if self.is_float {
            NumKind::Float
        } else {
            NumKind::Int
        };
        let mut v = if self.base == 10 {
            // apd's `Decimal.SetString` is `BaseContext.SetString`: parse, then round, whose
            // exponent check catches a last digit below the minimum exponent (`1.5e-100000`).
            let ctx = &Context::APD_BASE;
            let (mut v, mut r) = Decimal::set_string(ctx, buf);
            if r.is_ok() {
                let res = ctx.round_in_place(&mut v);
                r = ctx.go_error(res);
            }
            if r.is_err() && !v.is_zero() {
                return Err(NumError::msg(format!(
                    "exponent out of range in number {src:?}"
                )));
            }
            if r.is_err() {
                // apd leaves the coefficient set and the exponent zero.
                v.exponent = 0;
            }
            if let Some((power, binary)) = self.mul {
                let m = UBig::from(if binary { 1024u32 } else { 1000 }).pow(power as usize);
                let (prod, _) = Context::APD_BASE.mul(&v, &Decimal::from_parts(false, m, 0))?;
                let (i, res) = Context::APD_BASE.round_to_integral_exact(&prod)?;
                if res.inexact() {
                    return Err(NumError::msg("number cannot be represented as int"));
                }
                v = i;
            }
            v
        } else {
            let (neg, digits) = match buf.strip_prefix('-') {
                Some(d) => (true, d),
                None => (false, buf),
            };
            let coeff = if self.base == 10 {
                parse_digits(digits, "")
            } else {
                UBig::from_str_radix(digits, self.base).unwrap_or_default()
            };
            Decimal::from_parts(neg, coeff, 0)
        };
        if v.is_zero() {
            v.negative = false;
        }
        Ok(Num::new(kind, v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(s: &str) -> String {
        match parse_literal(s) {
            Ok(n) => format!("{:?} {}", n.kind(), n.to_json()),
            Err(e) => format!("error: {e}"),
        }
    }

    #[test]
    fn forms() {
        assert_eq!(lit("0"), "Int 0");
        assert_eq!(lit("1_000"), "Int 1000");
        assert_eq!(lit("0x1F"), "Int 31");
        assert_eq!(lit("0o17"), "Int 15");
        assert_eq!(lit("0b101"), "Int 5");
        assert_eq!(lit("1.50"), "Float 1.50");
        assert_eq!(lit("1."), "Float 1");
        assert_eq!(lit(".25"), "Float 0.25");
        assert_eq!(lit("1e3"), "Float 1E+3");
        assert_eq!(lit("6.67428e-11"), "Float 6.67428E-11");
        assert_eq!(lit("1K"), "Int 1000");
        assert_eq!(lit("1.5Gi"), "Int 1610612736");
        assert_eq!(lit("0M"), "Int 0");
        assert_eq!(lit("0.5K"), "Int 500");
        assert_eq!(lit("-0.0"), "Float 0.0");
        assert_eq!(lit("0e100001"), "Float 0");
        assert_eq!(lit("1.0005K"), "error: number cannot be represented as int");
        assert_eq!(
            lit("1e100001"),
            "error: exponent out of range in number \"1e100001\""
        );
        // The last digit's exponent is checked too (Go: apd rounds after parsing).
        assert_eq!(
            lit("1.5e-100000"),
            "error: exponent out of range in number \"1.5e-100000\""
        );
        assert_eq!(lit("0.1e-99999"), "Float 1E-100000");
        assert_eq!(lit("1__0"), "error: illegal '_' in number");
        assert_eq!(lit("01"), "error: illegal integer number \"01\"");
        assert_eq!(lit("0x"), "error: illegal hexadecimal number \"0x\"");
    }
}
