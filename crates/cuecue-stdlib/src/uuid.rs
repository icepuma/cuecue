//! `uuid`: RFC 4122 UUIDs as strings, following `github.com/google/uuid` v1.6.0.

use crate::StdError;
use crate::net::quote;
use dashu_int::ops::UnsignedAbs;
use dashu_int::{IBig, UBig};
use sha2::Digest;

/// The standard namespaces (`uuid.ns`).
pub mod ns {
    pub const DNS: &str = "6ba7b810-9dad-11d1-80b4-00c04fd430c8";
    pub const URL: &str = "6ba7b811-9dad-11d1-80b4-00c04fd430c8";
    pub const OID: &str = "6ba7b812-9dad-11d1-80b4-00c04fd430c8";
    pub const X500: &str = "6ba7b814-9dad-11d1-80b4-00c04fd430c8";
    pub const NIL: &str = "00000000-0000-0000-0000-000000000000";
}

/// Byte offsets of the 16 hex pairs in the dashed form.
const PAIRS: [usize; 16] = [0, 2, 4, 6, 9, 11, 14, 16, 19, 21, 24, 26, 28, 30, 32, 34];

fn xtob(s: &[u8], i: usize) -> Option<u8> {
    let hex = |c: u8| char::from(c).to_digit(16);
    u8::try_from(hex(s[i])? << 4 | hex(s[i + 1])?).ok()
}

fn format_err() -> StdError {
    StdError::new("invalid UUID format")
}

/// Strips the `urn:uuid:` prefix, or fails with Go's errors for bad lengths and prefixes.
fn unprefix(s: &[u8]) -> Result<&[u8], StdError> {
    match s.len() {
        36 | 32 | 38 => Ok(s),
        45 if s[..9].eq_ignore_ascii_case(b"urn:uuid:") => Ok(&s[9..]),
        45 => Err(StdError::new(format!(
            "invalid urn prefix: {}",
            quote(&s[..9])
        ))),
        n => Err(StdError::new(format!("invalid UUID length: {n}"))),
    }
}

fn dashed(s: &[u8]) -> Result<[u8; 16], StdError> {
    if [8, 13, 18, 23].iter().any(|&i| s[i] != b'-') {
        return Err(format_err());
    }
    let mut u = [0; 16];
    for (b, &x) in u.iter_mut().zip(&PAIRS) {
        *b = xtob(s, x).ok_or_else(format_err)?;
    }
    Ok(u)
}

/// Go's `uuid.Parse`: canonical, `urn:uuid:`, `{…}` (braces unchecked) or 32 hex digits.
pub fn parse_bytes(s: &str) -> Result<[u8; 16], StdError> {
    let s = unprefix(s.as_bytes())?;
    if s.len() == 32 {
        let mut u = [0; 16];
        for (i, b) in u.iter_mut().enumerate() {
            *b = xtob(s, 2 * i).ok_or_else(format_err)?;
        }
        return Ok(u);
    }
    dashed(if s.len() == 38 { &s[1..] } else { s })
}

/// `Valid(s)` (Go's `uuid.Validate`, which checks braces).
pub fn valid(s: &str) -> Result<(), StdError> {
    let b = s.as_bytes();
    if b.len() == 38 && (b[0] != b'{' || b[37] != b'}') {
        return Err(StdError::new("invalid bracketed UUID format"));
    }
    parse_bytes(s).map(drop)
}

/// The canonical lowercase form.
pub fn to_string(u: &[u8; 16]) -> String {
    let h = crate::encoding::hex::encode(u);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// `Parse(s)`: the canonical form.
pub fn parse(s: &str) -> Result<String, StdError> {
    parse_bytes(s).map(|u| to_string(&u))
}

/// `URN(s)`.
pub fn urn(s: &str) -> Result<String, StdError> {
    parse(s).map(|c| format!("urn:uuid:{c}"))
}

/// `FromInt(i)`: the UUID of `|i|`, which must fit in 128 bits.
pub fn from_int(i: &IBig) -> Result<String, StdError> {
    let b = i.unsigned_abs().to_be_bytes();
    if b.len() > 16 {
        return Err(StdError::new(format!(
            "invalid UUID (got {} bytes)",
            b.len()
        )));
    }
    let mut u = [0; 16];
    u[16 - b.len()..].copy_from_slice(&b);
    Ok(to_string(&u))
}

/// `ToInt(s)`.
pub fn to_int(s: &str) -> Result<IBig, StdError> {
    parse_bytes(s).map(|u| IBig::from(UBig::from_be_bytes(&u)))
}

/// `Variant(s)`: 0 invalid, 1 RFC 4122, 2 reserved, 3 Microsoft, 4 future.
pub fn variant(s: &str) -> Result<i64, StdError> {
    let b = parse_bytes(s)?[8];
    Ok(if b & 0xc0 == 0x80 {
        1
    } else if b & 0xe0 == 0xc0 {
        3
    } else if b & 0xe0 == 0xe0 {
        4
    } else {
        2
    })
}

/// `Version(s)`.
pub fn version(s: &str) -> Result<i64, StdError> {
    parse_bytes(s).map(|u| i64::from(u[6] >> 4))
}

fn from_hash(sum: &[u8], version: u8) -> String {
    let mut u = [0; 16];
    u.copy_from_slice(&sum[..16]);
    u[6] = (u[6] & 0x0f) | (version << 4);
    u[8] = (u[8] & 0x3f) | 0x80;
    to_string(&u)
}

/// `SHA1(space, data)`: a version 5 UUID.
pub fn sha1(space: &str, data: &[u8]) -> Result<String, StdError> {
    let ns = parse_bytes(space)?;
    Ok(from_hash(
        &sha1::Sha1::new()
            .chain_update(ns)
            .chain_update(data)
            .finalize(),
        5,
    ))
}

/// `MD5(space, data)`: a version 3 UUID.
pub fn md5(space: &str, data: &[u8]) -> Result<String, StdError> {
    let ns = parse_bytes(space)?;
    Ok(from_hash(
        &md5::Md5::new()
            .chain_update(ns)
            .chain_update(data)
            .finalize(),
        3,
    ))
}
