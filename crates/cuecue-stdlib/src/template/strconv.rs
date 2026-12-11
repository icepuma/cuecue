//! The parts of Go's `strconv` that `text/template` and `fmt` depend on: quoting, unquoting,
//! number literals and float formatting.

use super::unicode::decode_rune;
use super::unicode::is_print;

const LOWERHEX: &[u8; 16] = b"0123456789abcdef";

fn push_escaped_rune(buf: &mut String, r: u32, quote: u8, ascii_only: bool) {
    if r == u32::from(quote) || r == u32::from(b'\\') {
        buf.push('\\');
        buf.push(char::from(quote_byte(r)));
        return;
    }
    if ascii_only {
        if r < 0x80 && is_print(r) {
            buf.push(char::from(quote_byte(r)));
            return;
        }
    } else if is_print(r)
        && let Some(c) = char::from_u32(r)
    {
        buf.push(c);
        return;
    }
    match r {
        0x07 => buf.push_str("\\a"),
        0x08 => buf.push_str("\\b"),
        0x0C => buf.push_str("\\f"),
        0x0A => buf.push_str("\\n"),
        0x0D => buf.push_str("\\r"),
        0x09 => buf.push_str("\\t"),
        0x0B => buf.push_str("\\v"),
        _ if r < u32::from(b' ') || r == 0x7f => {
            buf.push_str("\\x");
            push_hex(buf, r, 2);
        }
        _ => {
            let r = if char::from_u32(r).is_none() {
                0xFFFD
            } else {
                r
            };
            if r < 0x10000 {
                buf.push_str("\\u");
                push_hex(buf, r, 4);
            } else {
                buf.push_str("\\U");
                push_hex(buf, r, 8);
            }
        }
    }
}

fn quote_byte(r: u32) -> u8 {
    u8::try_from(r).unwrap_or(b'?')
}

fn push_hex(buf: &mut String, r: u32, digits: u32) {
    for i in (0..digits).rev() {
        buf.push(char::from(LOWERHEX[((r >> (4 * i)) & 0xF) as usize]));
    }
}

fn quote_with(s: &[u8], quote: u8, ascii_only: bool) -> String {
    let mut buf = String::with_capacity(s.len() + 2);
    buf.push(char::from(quote));
    let mut i = 0;
    while i < s.len() {
        let (r, width) = decode_rune(&s[i..]);
        if width == 1 && r == 0xFFFD {
            buf.push_str("\\x");
            push_hex(&mut buf, u32::from(s[i]), 2);
        } else {
            push_escaped_rune(&mut buf, r, quote, ascii_only);
        }
        i += width;
    }
    buf.push(char::from(quote));
    buf
}

/// `strconv.Quote` over bytes.
pub(crate) fn quote_bytes(s: &[u8]) -> String {
    quote_with(s, b'"', false)
}

/// `strconv.Quote`.
pub(crate) fn quote(s: &str) -> String {
    quote_with(s.as_bytes(), b'"', false)
}

/// `strconv.QuoteToASCII` over bytes.
pub(crate) fn quote_ascii(s: &[u8]) -> String {
    quote_with(s, b'"', true)
}

/// `strconv.QuoteRune` / `QuoteRuneToASCII`.
pub(crate) fn quote_rune(r: u32, ascii_only: bool) -> String {
    let r = if char::from_u32(r).is_none() {
        0xFFFD
    } else {
        r
    };
    let mut buf = String::from("'");
    push_escaped_rune(&mut buf, r, b'\'', ascii_only);
    buf.push('\'');
    buf
}

/// `strconv.CanBackquote`.
pub(crate) fn can_backquote(s: &[u8]) -> bool {
    let mut i = 0;
    while i < s.len() {
        let (r, wid) = decode_rune(&s[i..]);
        i += wid;
        if wid > 1 {
            if r == 0xFEFF {
                return false;
            }
            continue;
        }
        if r == 0xFFFD {
            return false;
        }
        if (r < u32::from(b' ') && r != u32::from(b'\t')) || r == u32::from(b'`') || r == 0x7F {
            return false;
        }
    }
    true
}

fn unhex(b: u8) -> Option<u32> {
    char::from(b).to_digit(16)
}

/// `strconv.UnquoteChar`: returns (value, multibyte, tail).
pub(crate) fn unquote_char(s: &[u8], quote: u8) -> Option<(u32, bool, &[u8])> {
    let c = *s.first()?;
    if c == quote && (quote == b'\'' || quote == b'"') {
        return None;
    }
    if c >= 0x80 {
        let (r, size) = decode_rune(s);
        return Some((r, true, &s[size..]));
    }
    if c != b'\\' {
        return Some((u32::from(c), false, &s[1..]));
    }
    let c = *s.get(1)?;
    let mut s = &s[2..];
    let mut multibyte = false;
    let value = match c {
        b'a' => 7,
        b'b' => 8,
        b'f' => 0xC,
        b'n' => 0xA,
        b'r' => 0xD,
        b't' => 9,
        b'v' => 0xB,
        b'x' | b'u' | b'U' => {
            let n = match c {
                b'x' => 2,
                b'u' => 4,
                _ => 8,
            };
            let digits = s.get(..n)?;
            let mut v = 0u32;
            for &d in digits {
                v = v << 4 | unhex(d)?;
            }
            s = &s[n..];
            if c != b'x' {
                char::from_u32(v)?;
                multibyte = true;
            }
            v
        }
        b'0'..=b'7' => {
            let mut v = u32::from(c - b'0');
            let digits = s.get(..2)?;
            for &d in digits {
                if !(b'0'..=b'7').contains(&d) {
                    return None;
                }
                v = (v << 3) | u32::from(d - b'0');
            }
            s = &s[2..];
            if v > 255 {
                return None;
            }
            v
        }
        b'\\' => u32::from(b'\\'),
        b'\'' | b'"' => {
            if c != quote {
                return None;
            }
            u32::from(c)
        }
        _ => return None,
    };
    Some((value, multibyte, s))
}

/// `strconv.Unquote`; `None` is `ErrSyntax`.
/// Escapes like `\xff` may produce invalid UTF-8; Go keeps the raw bytes, and so do we.
pub(crate) fn unquote(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() < 2 {
        return None;
    }
    let quote = b[0];
    let end = b[1..].iter().position(|&c| c == quote)? + 2;
    match quote {
        b'`' => {
            if end != b.len() {
                return None;
            }
            Some(s[1..end - 1].bytes().filter(|&c| c != b'\r').collect())
        }
        b'"' | b'\'' => {
            let mut out = Vec::with_capacity(b.len());
            let mut rest = &b[1..];
            while let Some(&c) = rest.first() {
                if c == quote {
                    break;
                }
                if c == b'\n' {
                    return None;
                }
                let (r, multibyte, tail) = unquote_char(rest, quote)?;
                rest = tail;
                if r < 0x80 || !multibyte {
                    out.push(u8::try_from(r).unwrap_or(b'?'));
                } else {
                    let mut tmp = [0u8; 4];
                    out.extend_from_slice(
                        char::from_u32(r)
                            .unwrap_or('\u{FFFD}')
                            .encode_utf8(&mut tmp)
                            .as_bytes(),
                    );
                }
                if quote == b'\'' {
                    break;
                }
            }
            if rest != [quote] {
                return None;
            }
            Some(out)
        }
        _ => None,
    }
}

fn lower(c: u8) -> u8 {
    c | 0x20
}

/// `strconv` `underscoreOK`.
fn underscore_ok(s: &[u8]) -> bool {
    let mut saw = b'^';
    let mut i = 0;
    let mut s = s;
    if let Some(&c) = s.first()
        && (c == b'-' || c == b'+')
    {
        s = &s[1..];
    }
    let mut hex = false;
    if s.len() >= 2 && s[0] == b'0' && matches!(lower(s[1]), b'b' | b'o' | b'x') {
        i = 2;
        saw = b'0';
        hex = lower(s[1]) == b'x';
    }
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_digit() || hex && lower(c).is_ascii_hexdigit() {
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
        i += 1;
    }
    saw != b'_'
}

/// `strconv.ParseUint(s, 0, 64)`.
pub(crate) fn parse_uint(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }
    let (base, digits): (u32, &[u8]) = if b[0] == b'0' {
        match b.get(1).map(|&c| lower(c)) {
            Some(b'b') if b.len() >= 3 => (2, &b[2..]),
            Some(b'o') if b.len() >= 3 => (8, &b[2..]),
            Some(b'x') if b.len() >= 3 => (16, &b[2..]),
            _ => (8, &b[1..]),
        }
    } else {
        (10, b)
    };
    let mut n: u64 = 0;
    let mut underscores = false;
    for &c in digits {
        if c == b'_' {
            underscores = true;
            continue;
        }
        let d = char::from(c).to_digit(36).filter(|&d| d < base)?;
        n = n.checked_mul(u64::from(base))?.checked_add(u64::from(d))?;
    }
    if underscores && !underscore_ok(b) {
        return None;
    }
    Some(n)
}

/// `strconv.ParseInt(s, 0, 64)`.
pub(crate) fn parse_int(s: &str) -> Option<i64> {
    let (neg, rest) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    let u = parse_uint(rest)?;
    if neg {
        if u > 1 << 63 {
            return None;
        }
        Some(u.cast_signed().wrapping_neg())
    } else {
        i64::try_from(u).ok()
    }
}

/// `strconv.ParseFloat(s, 64)`; `None` on syntax or range error.
pub(crate) fn parse_float(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.contains(&b'_') && !underscore_ok(b) {
        return None;
    }
    let clean: String = s.chars().filter(|&c| c != '_').collect();
    let (neg, body) = match clean.as_bytes().first() {
        Some(b'+') => (false, &clean[1..]),
        Some(b'-') => (true, &clean[1..]),
        _ => (false, &clean[..]),
    };
    let lb = body.to_ascii_lowercase();
    if let Some(hex) = lb.strip_prefix("0x") {
        let v = parse_hex_float(hex)?;
        return Some(if neg { -v } else { v });
    }
    if !body
        .bytes()
        .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return None;
    }
    let v: f64 = body.parse().ok()?;
    if v.is_infinite() {
        return None;
    }
    Some(if neg { -v } else { v })
}

/// Hex float body (after `0x`), lower-cased, as Go's `readFloat` reads it.
fn parse_hex_float(s: &str) -> Option<f64> {
    let s = s.as_bytes();
    let (mut mantissa, mut trunc) = (0u64, false);
    let (mut sawdot, mut sawdigits) = (false, false);
    let (mut nd, mut nd_mant, mut dp) = (0i64, 0i64, 0i64);
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c == b'.' {
            if sawdot {
                break;
            }
            sawdot = true;
            dp = nd;
        } else if let Some(d) = char::from(c).to_digit(16) {
            sawdigits = true;
            if c == b'0' && nd == 0 {
                dp -= 1;
            } else {
                nd += 1;
                if nd_mant < 16 {
                    mantissa = mantissa * 16 + u64::from(d);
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
    dp *= 4;
    nd_mant *= 4;
    if s.get(i) != Some(&b'p') {
        return None;
    }
    i += 1;
    let mut esign = 1;
    match s.get(i) {
        Some(b'+') => i += 1,
        Some(b'-') => {
            i += 1;
            esign = -1;
        }
        _ => {}
    }
    if !s.get(i).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut e = 0i64;
    while let Some(&c) = s.get(i).filter(|c| c.is_ascii_digit()) {
        if e < 10000 {
            e = e * 10 + i64::from(c - b'0');
        }
        i += 1;
    }
    if i != s.len() {
        return None;
    }
    dp += e * esign;
    let exp = if mantissa == 0 { 0 } else { dp - nd_mant };
    atof_hex(mantissa, exp, trunc)
}

/// Go's `atofHex` for float64.
#[allow(clippy::cast_precision_loss)]
fn atof_hex(mut mantissa: u64, mut exp: i64, trunc: bool) -> Option<f64> {
    const MANTBITS: i64 = 52;
    const BIAS: i64 = -1023;
    let maxexp = (1i64 << 11) + BIAS - 2;
    let minexp = BIAS + 1;
    exp += MANTBITS;
    while mantissa != 0 && mantissa >> (MANTBITS + 2) == 0 {
        mantissa <<= 1;
        exp -= 1;
    }
    if trunc {
        mantissa |= 1;
    }
    while mantissa >> (1 + MANTBITS + 2) != 0 {
        mantissa = mantissa >> 1 | mantissa & 1;
        exp += 1;
    }
    while mantissa > 1 && exp < minexp - 2 {
        mantissa = mantissa >> 1 | mantissa & 1;
        exp += 1;
    }
    let mut round = mantissa & 3;
    mantissa >>= 2;
    round |= mantissa & 1;
    exp += 2;
    if round == 3 {
        mantissa += 1;
        if mantissa == 1 << (1 + MANTBITS) {
            mantissa >>= 1;
            exp += 1;
        }
    }
    if mantissa >> MANTBITS == 0 {
        exp = BIAS;
    }
    if exp > maxexp {
        return None;
    }
    let bits =
        (mantissa & ((1 << MANTBITS) - 1)) | (((exp - BIAS).cast_unsigned() & 0x7FF) << MANTBITS);
    Some(f64::from_bits(bits))
}

/// Decimal digits of a float: `digits` without leading/trailing zeros, decimal point position `dp`.
#[derive(Debug)]
struct Digits {
    d: Vec<u8>,
    dp: i64,
}

fn digits_from_exp(s: &str) -> Digits {
    // `s` is Rust's `{:e}` output for a positive finite value, e.g. "1.2345e-7".
    let (mant, exp) = s.split_once('e').unwrap_or((s, "0"));
    let exp: i64 = exp.parse().unwrap_or(0);
    let mut d: Vec<u8> = mant.bytes().filter(u8::is_ascii_digit).collect();
    while d.last() == Some(&b'0') {
        d.pop();
    }
    if d.is_empty() {
        return Digits { d, dp: 0 };
    }
    Digits { d, dp: exp + 1 }
}

fn digits_from_fixed(s: &str) -> Digits {
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let mut d: Vec<u8> = int.bytes().chain(frac.bytes()).collect();
    let mut dp = i64::try_from(int.len()).unwrap_or(0);
    let lead = d.iter().take_while(|&&c| c == b'0').count();
    d.drain(..lead);
    dp -= i64::try_from(lead).unwrap_or(0);
    while d.last() == Some(&b'0') {
        d.pop();
    }
    if d.is_empty() {
        dp = 0;
    }
    Digits { d, dp }
}

/// `strconv.AppendFloat(dst, v, fmt, prec, 64)`.
pub(crate) fn append_float(dst: &mut Vec<u8>, v: f64, fmt: u8, prec: i64) {
    if v.is_nan() {
        dst.extend_from_slice(b"NaN");
        return;
    }
    if v.is_infinite() {
        dst.extend_from_slice(if v < 0.0 { b"-Inf" } else { b"+Inf" });
        return;
    }
    let neg = v.is_sign_negative();
    let bits = v.to_bits();
    let mut exp = ((bits >> 52) & 0x7FF).cast_signed();
    let mut mant = bits & ((1 << 52) - 1);
    if exp == 0 {
        exp += 1;
    } else {
        mant |= 1 << 52;
    }
    exp -= 1023;
    match fmt {
        b'b' => {
            if neg {
                dst.push(b'-');
            }
            dst.extend_from_slice(mant.to_string().as_bytes());
            dst.push(b'p');
            let e = exp - 52;
            if e >= 0 {
                dst.push(b'+');
            }
            dst.extend_from_slice(e.to_string().as_bytes());
            return;
        }
        b'x' | b'X' => {
            fmt_x(dst, prec, fmt, neg, mant, exp);
            return;
        }
        _ => {}
    }
    let a = v.abs();
    let mut prec = prec;
    let (digs, shortest) = if mant == 0 {
        (
            Digits {
                d: Vec::new(),
                dp: 0,
            },
            prec < 0,
        )
    } else if prec < 0 {
        let d = digits_from_exp(&format!("{a:e}"));
        let nd = i64::try_from(d.d.len()).unwrap_or(0);
        prec = match fmt {
            b'e' | b'E' => (nd - 1).max(0),
            b'f' => (nd - d.dp).max(0),
            _ => nd,
        };
        (d, true)
    } else {
        let d = match fmt {
            b'e' | b'E' => digits_from_exp(&format!("{a:.*e}", usize::try_from(prec).unwrap_or(0))),
            b'f' => digits_from_fixed(&format!("{a:.*}", usize::try_from(prec).unwrap_or(0))),
            _ => {
                if prec == 0 {
                    prec = 1;
                }
                digits_from_exp(&format!("{a:.*e}", usize::try_from(prec - 1).unwrap_or(0)))
            }
        };
        (d, false)
    };
    fmt_efg(dst, neg, &digs, prec, fmt, shortest);
}

fn fmt_efg(
    dst: &mut Vec<u8>,
    neg: bool,
    digs: &Digits,
    mut prec: i64,
    mut fmt: u8,
    shortest: bool,
) {
    let s = &digs.d;
    let dp = digs.dp;
    let nd = i64::try_from(s.len()).unwrap_or(0);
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
            if prec > nd {
                prec = nd;
            }
            prec -= 1;
            fmt = fmt + b'e' - b'g';
        } else {
            if prec > dp {
                prec = nd;
            }
            prec = (prec - dp).max(0);
            fmt = b'f';
        }
    }
    let at = |i: i64| s[usize::try_from(i).unwrap_or(0)];
    match fmt {
        b'e' | b'E' => {
            if neg {
                dst.push(b'-');
            }
            dst.push(if nd != 0 { s[0] } else { b'0' });
            if prec > 0 {
                dst.push(b'.');
                let mut i = 1;
                let m = nd.min(prec + 1);
                while i < m {
                    dst.push(at(i));
                    i += 1;
                }
                for _ in i..=prec {
                    dst.push(b'0');
                }
            }
            dst.push(fmt);
            let mut exp = if nd == 0 { 0 } else { dp - 1 };
            if exp < 0 {
                dst.push(b'-');
                exp = -exp;
            } else {
                dst.push(b'+');
            }
            if exp < 10 {
                dst.push(b'0');
            }
            dst.extend_from_slice(exp.to_string().as_bytes());
        }
        b'f' => {
            if neg {
                dst.push(b'-');
            }
            if dp > 0 {
                let m = nd.min(dp);
                for i in 0..m {
                    dst.push(at(i));
                }
                for _ in m..dp {
                    dst.push(b'0');
                }
            } else {
                dst.push(b'0');
            }
            if prec > 0 {
                dst.push(b'.');
                let lz = prec.min((-dp).max(0));
                let off = dp + lz;
                let m = (prec - lz).min((nd - off).max(0));
                let tz = (prec - lz - m).max(0);
                dst.extend(std::iter::repeat_n(b'0', usize::try_from(lz).unwrap_or(0)));
                for i in 0..m {
                    dst.push(at(off + i));
                }
                dst.extend(std::iter::repeat_n(b'0', usize::try_from(tz).unwrap_or(0)));
            }
        }
        _ => {
            dst.push(b'%');
            dst.push(fmt);
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn fmt_x(dst: &mut Vec<u8>, prec: i64, fmt: u8, neg: bool, mut mant: u64, mut exp: i64) {
    if mant == 0 {
        exp = 0;
    }
    mant <<= 60 - 52;
    while mant != 0 && mant & (1 << 60) == 0 {
        mant <<= 1;
        exp -= 1;
    }
    if (0..15).contains(&prec) {
        let shift = (prec * 4) as u32;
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
        LOWERHEX
    };
    if neg {
        dst.push(b'-');
    }
    dst.push(b'0');
    dst.push(fmt);
    dst.push(b'0' + ((mant >> 60) & 1) as u8);
    mant <<= 4;
    if prec < 0 && mant != 0 {
        dst.push(b'.');
        while mant != 0 {
            dst.push(hex[((mant >> 60) & 15) as usize]);
            mant <<= 4;
        }
    } else if prec > 0 {
        dst.push(b'.');
        for _ in 0..prec {
            dst.push(hex[((mant >> 60) & 15) as usize]);
            mant <<= 4;
        }
    }
    dst.push(if fmt == b'X' { b'P' } else { b'p' });
    if exp < 0 {
        dst.push(b'-');
        exp = -exp;
    } else {
        dst.push(b'+');
    }
    if exp < 10 {
        dst.push(b'0');
    }
    dst.extend_from_slice(exp.to_string().as_bytes());
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn f(v: f64, fmt: u8, prec: i64) -> String {
        let mut b = Vec::new();
        append_float(&mut b, v, fmt, prec);
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn floats() {
        assert_eq!(f(1e6, b'g', -1), "1e+06");
        assert_eq!(f(123_456.0, b'g', -1), "123456");
        assert_eq!(f(1.5, b'g', 3), "1.5");
        assert_eq!(f(0.5, b'f', 0), "0");
        assert_eq!(f(2.5, b'e', 0), "2e+00");
        assert_eq!(f(0.0, b'e', -1), "0e+00");
        assert_eq!(f(1e-7, b'g', -1), "1e-07");
        assert_eq!(f(1.0, b'x', -1), "0x1p+00");
        assert_eq!(f(3.0, b'b', -1), "6755399441055744p-51");
        assert_eq!(quote("a\u{7f}\u{a0}é\n"), r#""a\x7f\u00a0é\n""#);
    }
}
