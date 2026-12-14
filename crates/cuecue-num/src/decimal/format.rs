//! Decimal formatting with the verbs from apd's `Decimal.Append`.

use super::{Decimal, Form};
use std::fmt::{self, Write};

impl Decimal {
    /// Write the exact decimal in apd's e, E, f, g, or G notation.
    /// General notation uses fixed point for nonpositive exponents with an adjusted
    /// exponent of at least -6, and scientific notation otherwise.
    pub fn write_format(&self, out: &mut impl Write, format: u8) -> fmt::Result {
        if self.negative {
            out.write_char('-')?;
        }
        match self.form {
            Form::Finite => {}
            Form::NaN => return out.write_str("NaN"),
            Form::NaNSignaling => return out.write_str("sNaN"),
            Form::Infinite => return out.write_str("Infinity"),
        }
        let mut stack = [0u8; 39];
        let heap;
        let digits = if let Ok(v) = u128::try_from(&self.coeff) {
            u128_digits(v, &mut stack)
        } else {
            heap = self.coeff.to_string();
            heap.as_str()
        };
        let exp = i64::from(self.exponent);
        match format {
            b'e' | b'E' => return write_e(out, exp, digits, char::from(format)),
            b'f' => return write_f(out, exp, digits),
            _ => {}
        }
        let mut digit_len = len(digits);
        if self.coeff.is_zero() && (-2000..0).contains(&exp) {
            digit_len -= exp;
        }
        let adj = exp + digit_len - 1;
        if exp <= 0 && adj >= -6 {
            write_f(out, exp, digits)
        } else {
            write_e(out, exp, digits, if format == b'g' { 'e' } else { 'E' })
        }
    }
}

/// The decimal digits of `v`, written into the end of `buf` without allocating.
pub(crate) fn u128_digits(v: u128, buf: &mut [u8; 39]) -> &str {
    fn put(mut v: u64, buf: &mut [u8], mut i: usize, min: usize) -> usize {
        let end = i;
        loop {
            i -= 1;
            #[allow(clippy::cast_possible_truncation)] // a single digit
            {
                buf[i] = b'0' + (v % 10) as u8;
            }
            v /= 10;
            if v == 0 && end - i >= min {
                return i;
            }
        }
    }
    const E19: u128 = 10u128.pow(19);
    let mut i = buf.len();
    let mut v = v;
    // Machine-word chunks of 19 digits, as `u128` division is slow.
    while v >= E19 {
        #[allow(clippy::cast_possible_truncation)] // below 10^19
        {
            i = put((v % E19) as u64, buf, i, 19);
        }
        v /= E19;
    }
    #[allow(clippy::cast_possible_truncation)] // below 10^19
    {
        i = put(v as u64, buf, i, 1);
    }
    std::str::from_utf8(&buf[i..]).unwrap_or_default()
}

fn len(digits: &str) -> i64 {
    i64::try_from(digits.len()).unwrap_or(i64::MAX)
}

fn write_e(out: &mut impl Write, exp: i64, digits: &str, exp_char: char) -> fmt::Result {
    let adj = exp + len(digits) - 1;
    out.write_str(&digits[..1])?;
    if digits.len() > 1 {
        out.write_char('.')?;
        out.write_str(&digits[1..])?;
    }
    out.write_char(exp_char)?;
    out.write_char(if adj < 0 { '-' } else { '+' })?;
    write!(out, "{}", adj.unsigned_abs())
}

fn write_f(out: &mut impl Write, exp: i64, digits: &str) -> fmt::Result {
    if exp < 0 {
        let left = -exp - len(digits);
        if left >= 0 {
            out.write_str("0.")?;
            for _ in 0..left {
                out.write_char('0')?;
            }
            out.write_str(digits)
        } else {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let offset = (-left) as usize;
            out.write_str(&digits[..offset])?;
            out.write_char('.')?;
            out.write_str(&digits[offset..])
        }
    } else {
        out.write_str(digits)?;
        for _ in 0..exp {
            out.write_char('0')?;
        }
        Ok(())
    }
}

impl fmt::Display for Decimal {
    /// apd's `String()`: the `%G` form, e.g. `1.50`, `1E+10`, `-Infinity`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_format(f, b'G')
    }
}
