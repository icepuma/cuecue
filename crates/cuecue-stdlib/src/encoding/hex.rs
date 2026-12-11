//! `encoding/hex`: Go's `encoding/hex`.

use crate::StdError;
use std::fmt::Write as _;

const HEX: &[u8; 16] = b"0123456789abcdef";

fn unhex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// `EncodedLen(n)`.
pub fn encoded_len(n: i64) -> i64 {
    n.wrapping_mul(2)
}

/// `DecodedLen(x)`.
pub fn decoded_len(x: i64) -> i64 {
    x / 2
}

/// `Encode(src)`.
pub fn encode(src: &[u8]) -> String {
    let mut s = String::with_capacity(src.len() * 2);
    for &b in src {
        s.push(HEX[usize::from(b >> 4)].into());
        s.push(HEX[usize::from(b & 15)].into());
    }
    s
}

/// Go's `InvalidByteError`: `%#U` of the byte taken as a rune.
fn invalid_byte(b: u8) -> StdError {
    let printable = matches!(b, 0x20..=0x7e | 0xa1..=0xff) && b != 0xad;
    if printable {
        StdError::new(format!(
            "encoding/hex: invalid byte: U+{b:04X} '{}'",
            char::from(b)
        ))
    } else {
        StdError::new(format!("encoding/hex: invalid byte: U+{b:04X}"))
    }
}

/// `Decode(s)`.
pub fn decode(src: &[u8]) -> Result<Vec<u8>, StdError> {
    let mut out = Vec::with_capacity(src.len() / 2);
    let (pairs, rest) = src.as_chunks::<2>();
    for &[hi, lo] in pairs {
        let hi = unhex(hi).ok_or_else(|| invalid_byte(hi))?;
        let lo = unhex(lo).ok_or_else(|| invalid_byte(lo))?;
        out.push(hi << 4 | lo);
    }
    if let [c] = *rest {
        unhex(c).ok_or_else(|| invalid_byte(c))?;
        return Err(StdError::new("encoding/hex: odd length hex string"));
    }
    Ok(out)
}

/// `Dump(data)`: the output of `hexdump -C`.
pub fn dump(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len().div_ceil(16) * 79);
    for (line, chunk) in data.chunks(16).enumerate() {
        // Go's offset is a wrapping 32-bit counter.
        #[allow(clippy::cast_possible_truncation)]
        let off = line.wrapping_mul(16) as u32;
        let _ = write!(s, "{off:08x}  ");
        for i in 0..16 {
            match chunk.get(i) {
                Some(&b) => {
                    s.push(HEX[usize::from(b >> 4)].into());
                    s.push(HEX[usize::from(b & 15)].into());
                    s.push(' ');
                }
                None => s.push_str("   "),
            }
            match i {
                7 => s.push(' '),
                15 => s.push_str(" |"),
                _ => {}
            }
        }
        s.extend(chunk.iter().map(|&b| {
            if (32..=126).contains(&b) {
                char::from(b)
            } else {
                '.'
            }
        }));
        s.push_str("|\n");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_partial_line() {
        assert_eq!(
            dump(b"hello"),
            "00000000  68 65 6c 6c 6f                                    |hello|\n"
        );
        assert_eq!(
            decode(b"0g").expect_err("error").message(),
            "encoding/hex: invalid byte: U+0067 'g'"
        );
        assert_eq!(
            decode(b"abc").expect_err("error").message(),
            "encoding/hex: odd length hex string"
        );
    }
}
