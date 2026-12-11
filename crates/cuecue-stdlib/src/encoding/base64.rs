//! `encoding/base64`: Go's `base64.StdEncoding` (padded, non-strict, skips `\r`/`\n` on decode).
//!
//! CUE's first argument selects the encoding; only `null` (standard) is supported. The evaluator
//! rejects anything else with [`unsupported_encoding`] before calling in here.

use crate::StdError;

const ENCODE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const INVALID: u8 = 0xff;
const DECODE: [u8; 256] = {
    let mut t = [INVALID; 256];
    let mut i = 0u8;
    while i < 64 {
        t[ENCODE[i as usize] as usize] = i;
        i += 1;
    }
    t
};

/// The four characters of the 24-bit group `v`.
fn sextets(v: u32) -> [u8; 4] {
    [18, 12, 6, 0].map(|s| ENCODE[(v >> s) as usize & 63])
}

/// The three bytes of four decoded sextets.
fn octets(sext: [u8; 4]) -> [u8; 3] {
    let group = sext.iter().fold(0u32, |acc, &s| acc << 6 | u32::from(s));
    let [_, hi, mid, lo] = group.to_be_bytes();
    [hi, mid, lo]
}

/// The error for a non-`null` encoding argument. `detail` is the evaluator's message for the
/// argument (e.g. `cannot use value "x" (type string) as null`).
pub fn unsupported_encoding(detail: &str) -> StdError {
    StdError::new(format!("base64: unsupported encoding: {detail}"))
}

/// `EncodedLen(null, n)`, with Go's wrapping `int` arithmetic.
pub fn encoded_len(n: i64) -> i64 {
    (n.wrapping_add(2) / 3).wrapping_mul(4)
}

/// `DecodedLen(null, x)`.
pub fn decoded_len(x: i64) -> i64 {
    (x / 4).wrapping_mul(3)
}

/// `Encode(null, src)`.
pub fn encode(src: &[u8]) -> String {
    let mut out = Vec::with_capacity(src.len().div_ceil(3) * 4);
    let (groups, rest) = src.as_chunks::<3>();
    for &[x, y, z] in groups {
        out.extend_from_slice(&sextets(u32::from_be_bytes([0, x, y, z])));
    }
    match *rest {
        [x] => out.extend_from_slice(&sextets(u32::from_be_bytes([0, x, 0, 0]))[..2]),
        [x, y] => out.extend_from_slice(&sextets(u32::from_be_bytes([0, x, y, 0]))[..3]),
        _ => {}
    }
    out.resize(out.len().next_multiple_of(4), b'=');
    // The alphabet is ASCII.
    String::from_utf8(out).unwrap_or_default()
}

fn corrupt(at: usize) -> StdError {
    StdError::new(format!("illegal base64 data at input byte {at}"))
}

fn is_nl(b: u8) -> bool {
    b == b'\n' || b == b'\r'
}

/// `Decode(null, s)`.
pub fn decode(src: &[u8]) -> Result<Vec<u8>, StdError> {
    let mut out = Vec::with_capacity(src.len() / 4 * 3 + 3);
    let mut si = 0;
    while si < src.len() {
        // Fast path: four alphabet characters.
        if let Some(&q) = src.get(si..).and_then(|r| r.first_chunk::<4>()) {
            let q = q.map(|c| DECODE[c as usize]);
            if (q[0] | q[1] | q[2] | q[3]) & 0xc0 == 0 {
                out.extend_from_slice(&octets(q));
                si += 4;
                continue;
            }
        }
        si = quantum(&mut out, src, si)?;
    }
    Ok(out)
}

/// Go's `decodeQuantum`: one 4-character group, skipping newlines and handling padding.
fn quantum(out: &mut Vec<u8>, src: &[u8], mut si: usize) -> Result<usize, StdError> {
    let mut dbuf = [0u8; 4];
    let mut dlen = 4;
    let mut j = 0;
    let mut trailing = None;
    while j < 4 {
        let Some(&c) = src.get(si) else {
            return match j {
                0 => Ok(si),
                _ => Err(corrupt(si - j)),
            };
        };
        si += 1;
        let v = DECODE[c as usize];
        if v != INVALID {
            dbuf[j] = v;
            j += 1;
            continue;
        }
        if is_nl(c) {
            continue;
        }
        if c != b'=' || j < 2 {
            return Err(corrupt(si - 1));
        }
        if j == 2 {
            while si < src.len() && is_nl(src[si]) {
                si += 1;
            }
            if si == src.len() {
                return Err(corrupt(src.len()));
            }
            if src[si] != b'=' {
                return Err(corrupt(si - 1));
            }
            si += 1;
        }
        while si < src.len() && is_nl(src[si]) {
            si += 1;
        }
        if si < src.len() {
            trailing = Some(si);
        }
        dlen = j;
        break;
    }
    out.extend_from_slice(&octets(dbuf)[..dlen - 1]);
    match trailing {
        Some(at) => Err(corrupt(at)),
        None => Ok(si),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for n in 0..40u8 {
            let data: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(decode(encode(&data).as_bytes()).expect("ok"), data);
        }
        assert_eq!(decode(b"Zm9v\r\nYmFy").expect("ok"), b"foobar");
        assert_eq!(
            decode(b"Z===").expect_err("error").message(),
            "illegal base64 data at input byte 1"
        );
        assert_eq!(
            decode(b"Zg==x").expect_err("error").message(),
            "illegal base64 data at input byte 4"
        );
    }
}
