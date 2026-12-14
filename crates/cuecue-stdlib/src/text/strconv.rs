//! CUE's `strconv` package. Integers are arbitrary precision ([`IBig`]), as in CUE.

mod float;
mod number;

pub use float::{float_format_from_int, float_format_from_str, format_float, parse_float};
pub use number::parse_number;

use crate::StdError;
use dashu_int::ops::{BitTest, UnsignedAbs};
use dashu_int::{IBig, UBig};

/// `strconv.IntSize`.
pub const INT_SIZE: i64 = 64;

/// Go's `*strconv.NumError` text: `strconv.<func>: parsing "<input>": <reason>`.
pub(crate) fn num_error(func: &str, input: &str, reason: &str) -> StdError {
    StdError::new(format!(
        "strconv.{func}: parsing {}: {reason}",
        quote(input)
    ))
}

const SYNTAX: &str = "invalid syntax";
const RANGE: &str = "value out of range";

/// `strconv.ParseBool` (also a validator).
pub fn parse_bool(s: &str) -> Result<bool, StdError> {
    match s {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => Err(num_error("ParseBool", s, SYNTAX)),
    }
}

/// `strconv.FormatBool`.
pub fn format_bool(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

/// Go's `big.Int.SetString(s, base)`: `None` on a syntax error.
fn big_set_string(s: &str, base: i64) -> Result<Option<IBig>, StdError> {
    let mut b = s.as_bytes();
    // Go reads the sign before it validates the base (by panicking).
    let neg = match b.first() {
        None => return Ok(None),
        Some(b'-') => true,
        Some(_) => false,
    };
    if base != 0 && !(2..=62).contains(&base) {
        return Err(StdError::new(format!("invalid number base {base}")));
    }
    if matches!(b.first(), Some(b'-' | b'+')) {
        b = &b[1..];
    }
    let mut radix = u32::try_from(base).unwrap_or(10);
    let mut prev = b'.';
    let mut count = 0;
    let mut octal_zero = false;
    if base == 0 {
        radix = 10;
        if b.first() == Some(&b'0') {
            prev = b'0';
            count = 1;
            b = &b[1..];
            match b.first() {
                Some(b'b' | b'B') => (radix, count, b) = (2, 0, &b[1..]),
                Some(b'o' | b'O') => (radix, count, b) = (8, 0, &b[1..]),
                Some(b'x' | b'X') => (radix, count, b) = (16, 0, &b[1..]),
                Some(_) => (radix, count, octal_zero) = (8, 0, true),
                None => {}
            }
        }
    }
    let mut digits: Vec<u8> = Vec::with_capacity(b.len());
    let mut bad_sep = false;
    for &c in b {
        if c == b'_' && base == 0 {
            bad_sep |= prev != b'0';
            prev = b'_';
            continue;
        }
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'z' => c - b'a' + 10,
            b'A'..=b'Z' if radix <= 36 => c - b'A' + 10,
            b'A'..=b'Z' => c - b'A' + 36,
            _ => return Ok(None),
        };
        if u32::from(d) >= radix {
            return Ok(None);
        }
        prev = b'0';
        count += 1;
        digits.push(d);
    }
    if bad_sep || prev == b'_' {
        return Ok(None);
    }
    if count == 0 && !octal_zero {
        return Ok(None);
    }
    let mag = digits_to_ubig(&digits, radix);
    Ok(Some(if neg {
        -IBig::from(mag)
    } else {
        IBig::from(mag)
    }))
}

/// Accumulates base-`radix` digit values, a machine word at a time.
fn digits_to_ubig(digits: &[u8], radix: u32) -> UBig {
    let mut acc = UBig::ZERO;
    for chunk in digits.chunks(8) {
        let (mut word, mut scale) = (0u64, 1u64);
        for &d in chunk {
            word = word * u64::from(radix) + u64::from(d);
            scale *= u64::from(radix);
        }
        acc = acc * UBig::from(scale) + UBig::from(word);
    }
    acc
}

fn bit_len(i: &IBig) -> usize {
    i.unsigned_abs().bit_len()
}

/// `strconv.ParseInt`: arbitrary precision; `bit_size` 0 means unbounded.
pub fn parse_int(s: &str, base: i64, bit_size: i64) -> Result<IBig, StdError> {
    parse_int_as("ParseInt", s, base, bit_size)
}

fn parse_int_as(func: &str, s: &str, base: i64, bit_size: i64) -> Result<IBig, StdError> {
    if bit_size < 0 {
        return Err(num_error(func, s, RANGE));
    }
    let Some(i) = big_set_string(s, base)? else {
        return Err(num_error(func, s, SYNTAX));
    };
    let bits = usize::try_from(bit_size).unwrap_or(usize::MAX);
    if bits == 0 || bit_len(&i) < bits {
        return Ok(i);
    }
    if i < IBig::ZERO && bit_len(&i) == bits && bit_len(&(&i + IBig::ONE)) < bits {
        return Ok(i);
    }
    Err(num_error(func, s, RANGE))
}

/// `strconv.ParseUint`.
pub fn parse_uint(s: &str, base: i64, bit_size: i64) -> Result<IBig, StdError> {
    let range = || num_error("ParseUint", s, RANGE);
    if bit_size < 0 {
        return Err(range());
    }
    let Some(i) = big_set_string(s, base)? else {
        return Err(num_error("ParseUint", s, SYNTAX));
    };
    if i < IBig::ZERO {
        return Err(range());
    }
    let bits = usize::try_from(bit_size).unwrap_or(usize::MAX);
    if bits == 0 || bit_len(&i) <= bits {
        return Ok(i);
    }
    Err(range())
}

/// `strconv.Atoi`: `ParseInt(s, 10, 0)`.
pub fn atoi(s: &str) -> Result<IBig, StdError> {
    parse_int_as("Atoi", s, 10, 0)
}

/// `strconv.FormatInt`: `i` in base 2..=62 (digits `0-9a-zA-Z`).
pub fn format_int(i: &IBig, base: i64) -> Result<String, StdError> {
    const DIGITS: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let Some(radix) = u32::try_from(base).ok().filter(|b| (2..=62).contains(b)) else {
        return Err(StdError::new("invalid base"));
    };
    if radix <= 36 {
        return Ok(i.in_radix(radix.try_into().unwrap_or(10)).to_string());
    }
    let mut mag = i.unsigned_abs();
    let r = UBig::from(radix);
    let mut out = Vec::new();
    while mag > UBig::ZERO {
        let (q, d) = (&mag / &r, &mag % &r);
        out.push(DIGITS[usize::try_from(d).unwrap_or(0)]);
        mag = q;
    }
    if out.is_empty() {
        out.push(b'0');
    }
    if *i < IBig::ZERO {
        out.push(b'-');
    }
    out.reverse();
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// `strconv.FormatUint` (same as [`format_int`] in CUE).
pub fn format_uint(i: &IBig, base: i64) -> Result<String, StdError> {
    format_int(i, base)
}

/// `strconv.IsPrint` (also a validator): Go's definition, for any `rune` value.
pub fn is_print(r: i64) -> bool {
    rune(r).is_some_and(cuecue_syntax::literal::is_print)
}

/// `strconv.IsGraphic` (also a validator): printable or a Unicode space (`Zs`).
pub fn is_graphic(r: i64) -> bool {
    rune(r).is_some_and(cuecue_syntax::literal::is_graphic)
}

fn rune(r: i64) -> Option<char> {
    u32::try_from(r).ok().and_then(char::from_u32)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Plain,
    Ascii,
    Graphic,
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Go's `appendEscapedRune`.
fn escape_rune(out: &mut String, c: char, quote: char, mode: Mode) {
    if c == quote || c == '\\' {
        out.push('\\');
        out.push(c);
        return;
    }
    let r = i64::from(u32::from(c));
    let keep = match mode {
        Mode::Ascii => c.is_ascii() && is_print(r),
        Mode::Plain => is_print(r),
        Mode::Graphic => is_graphic(r),
    };
    if keep {
        out.push(c);
        return;
    }
    let simple = match c {
        '\x07' => "\\a",
        '\x08' => "\\b",
        '\x0c' => "\\f",
        '\n' => "\\n",
        '\r' => "\\r",
        '\t' => "\\t",
        '\x0b' => "\\v",
        _ => "",
    };
    if !simple.is_empty() {
        out.push_str(simple);
        return;
    }
    let r = u32::from(c);
    let (prefix, width) = match r {
        0..0x20 | 0x7f => ("\\x", 2),
        0..0x10000 => ("\\u", 4),
        _ => ("\\U", 8),
    };
    out.push_str(prefix);
    for k in (0..width).rev() {
        out.push(char::from(HEX[(r >> (4 * k) & 0xF) as usize]));
    }
}

fn quote_with(s: &[u8], mode: Mode) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for chunk in s.utf8_chunks() {
        for c in chunk.valid().chars() {
            escape_rune(&mut out, c, '"', mode);
        }
        for b in chunk.invalid() {
            let _ = write!(out, r"\x{b:02x}");
        }
    }
    out.push('"');
    out
}

/// `strconv.Quote`: a double-quoted Go string literal.
pub fn quote(s: &str) -> String {
    quote_bytes(s.as_bytes())
}

/// Go strings can contain arbitrary bytes. Escape malformed UTF-8 byte by byte.
pub fn quote_bytes(s: &[u8]) -> String {
    quote_with(s, Mode::Plain)
}

/// `strconv.QuoteToASCII`.
pub fn quote_to_ascii(s: &str) -> String {
    quote_with(s.as_bytes(), Mode::Ascii)
}

/// `strconv.QuoteToGraphic`.
pub fn quote_to_graphic(s: &str) -> String {
    quote_with(s.as_bytes(), Mode::Graphic)
}

fn quote_rune_with(r: i64, mode: Mode) -> String {
    let c = u32::try_from(r)
        .ok()
        .and_then(char::from_u32)
        .unwrap_or('\u{FFFD}');
    let mut out = String::from("'");
    escape_rune(&mut out, c, '\'', mode);
    out.push('\'');
    out
}

/// `strconv.QuoteRune`: a single-quoted Go rune literal (invalid runes become `U+FFFD`).
pub fn quote_rune(r: i64) -> String {
    quote_rune_with(r, Mode::Plain)
}

/// `strconv.QuoteRuneToASCII`.
pub fn quote_rune_to_ascii(r: i64) -> String {
    quote_rune_with(r, Mode::Ascii)
}

/// `strconv.QuoteRuneToGraphic`.
pub fn quote_rune_to_graphic(r: i64) -> String {
    quote_rune_with(r, Mode::Graphic)
}

/// `strconv.Unquote`: decodes a CUE string literal (any quote style, including `#"..."#` and
/// multi-line). Bytes literals decode to their bytes, read as UTF-8.
pub fn unquote(s: &str) -> Result<String, StdError> {
    use cuecue_syntax::literal::{Unquoted, unquote};
    match unquote(s) {
        Ok(Unquoted::Str(s)) => Ok(s),
        Ok(Unquoted::Bytes(b)) => Ok(String::from_utf8_lossy(&b).into_owned()),
        Err(e) => Err(StdError::new(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints() {
        assert_eq!(parse_int("0x_1F", 0, 64), Ok(IBig::from(31)));
        assert!(parse_int("08", 0, 0).is_err());
        assert_eq!(parse_int("-128", 10, 8), Ok(IBig::from(-128)));
        assert!(parse_int("128", 10, 8).is_err());
        assert_eq!(format_int(&IBig::from(-255), 16).as_deref(), Ok("-ff"));
        assert_eq!(format_int(&IBig::from(255), 62).as_deref(), Ok("47"));
    }

    #[test]
    fn quoting() {
        assert_eq!(
            quote_bytes(b"a\xff\xc2\x80\xe2\x82"),
            r#""a\xff\u0080\xe2\x82""#
        );
        assert_eq!(quote("a\"\n\u{7f}é\u{2028}"), r#""a\"\n\x7fé\u2028""#);
        assert_eq!(quote_to_ascii("\u{e9}\u{1f600}"), "\"\\u00e9\\U0001f600\"");
        assert_eq!(quote_rune(-1), "'�'");
    }
}
