//! `net`: IP addresses and prefixes (Go's `net/netip`), host:port handling, `FQDN`, and URL
//! validation and escaping (Go's `net/url`).
//!
//! CUE's `#IP` arguments are strings, bytes or lists of byte values; the evaluator turns them into
//! an [`IpArg`]. Validators return `Ok(bool)` or an error, like the Go builtins.

mod host;
mod ip;
mod url;

pub use host::{fqdn, join_host_port, split_host_port};
pub use ip::{Addr, Prefix, parse_addr, parse_prefix};
pub use url::{abs_url, path_escape, path_unescape, query_escape, query_unescape, url};

use crate::StdError;
use dashu_int::{IBig, UBig};
use std::fmt::Write as _;

/// Go's `strconv.Quote` of possibly invalid UTF-8.
// ponytail: non-ASCII runes count as printable unless `char::is_control`; Go uses `unicode.IsPrint`
// tables. Switch to the `text` package's `strconv.Quote` once it lands.
pub(crate) fn quote(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for chunk in s.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                '\x07' => out.push_str("\\a"),
                '\x08' => out.push_str("\\b"),
                '\x0c' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\x0b' => out.push_str("\\v"),
                c if c < ' ' || c == '\x7f' => {
                    let _ = write!(out, "\\x{:02x}", u32::from(c));
                }
                c if !is_print(c) => {
                    let _ = match u32::from(c) {
                        n @ ..0x10000 => write!(out, "\\u{n:04x}"),
                        n => write!(out, "\\U{n:08x}"),
                    };
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            let _ = write!(out, "\\x{b:02x}");
        }
    }
    out.push('"');
    out
}

fn is_print(c: char) -> bool {
    c.is_ascii()
        || !(c.is_control()
            || c.is_whitespace()
            || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}'))
}

/// A CUE `#IP` argument.
#[derive(Clone, Copy, Debug)]
pub enum IpArg<'a> {
    /// A string or bytes value, parsed with `netip.ParseAddr`.
    Text(&'a [u8]),
    /// A list of integers, one per byte.
    List(&'a [i64]),
}

/// Go's `netGetIP`.
pub fn ip(arg: IpArg<'_>) -> Result<Addr, StdError> {
    match arg {
        IpArg::Text(s) => parse_addr(s),
        IpArg::List(l) => {
            let bytes = l
                .iter()
                .map(|&v| {
                    u8::try_from(v).map_err(|_| StdError::new(format!("invalid IP byte value {v}")))
                })
                .collect::<Result<Vec<u8>, _>>()?;
            Addr::from_slice(&bytes)
                .ok_or_else(|| StdError::new(format!("invalid IP length {}", bytes.len())))
        }
    }
}

/// `ParseIP(s)`: the 4 or 16 bytes of the address.
pub fn parse_ip(s: &str) -> Result<Vec<u8>, StdError> {
    parse_addr(s.as_bytes())
        .map(|a| a.as_slice().to_vec())
        .map_err(|_| StdError::new(format!("invalid IP address {}", quote(s.as_bytes()))))
}

/// `ToIP4(ip)`.
pub fn to_ip4(arg: IpArg<'_>) -> Result<[u8; 4], StdError> {
    let a = ip(arg)?;
    <[u8; 4]>::try_from(a.as_slice()).map_err(|_| {
        StdError::new(format!(
            "cannot convert {} to IPv4",
            quote(a.to_string().as_bytes())
        ))
    })
}

/// Go's `netIPAdd`: `addr + offset`, failing outside the address family's range.
fn add(addr: &Addr, offset: &IBig) -> Result<Addr, StdError> {
    let sum = IBig::from(UBig::from_be_bytes(addr.as_slice())) + offset;
    let Ok(sum) = UBig::try_from(sum) else {
        return Err(StdError::new(
            "IP address arithmetic resulted in out-of-range address (underflow)",
        ));
    };
    let b = sum.to_be_bytes();
    let size = addr.as_slice().len();
    if b.len() > size {
        return Err(StdError::new(
            "IP address arithmetic resulted in out-of-range address (overflow)",
        ));
    }
    let mut out = vec![0; size - b.len()];
    out.extend_from_slice(&b);
    Ok(Addr::from_slice(&out).unwrap_or_else(|| Addr::from4([0; 4])))
}

/// `AddIP(ip, offset)`: a CIDR stays a CIDR (`10.0.0.1/8` + 1 = `10.0.0.2/8`).
pub fn add_ip(arg: IpArg<'_>, offset: &IBig) -> Result<String, StdError> {
    if let IpArg::Text(s) = arg
        && let Ok(p) = parse_prefix(s)
    {
        return Ok(Prefix::new(&add(p.addr(), offset)?, p.bits()).to_string());
    }
    Ok(add(&ip(arg)?, offset)?.to_string())
}

/// `AddIPCIDR(ip, offset)`: moves the prefix by `offset` whole networks.
pub fn add_ip_cidr(cidr: &[u8], offset: &IBig) -> Result<String, StdError> {
    let p = parse_prefix(cidr)?;
    let shifted = offset << (p.addr().bit_len() - p.bits()) as usize;
    Ok(Prefix::new(&add(p.addr(), &shifted)?, p.bits()).to_string())
}

/// The result of `ParseCIDR`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCidr {
    pub prefix_mask: String,
    pub prefix_len: u32,
    pub prefix_addr: String,
    /// Only for IPv4 prefixes.
    pub broadcast_addr: Option<String>,
}

/// `ParseCIDR(s)`.
pub fn parse_cidr(s: &str) -> Result<ParsedCidr, StdError> {
    let p = parse_prefix(s.as_bytes())?;
    let len = p.addr().as_slice().len();
    let mask_bits = u128::MAX.checked_shl(128 - p.bits()).unwrap_or(0);
    let mask = mask_bits.to_be_bytes();
    let mask = &mask[..len];
    let network = p.masked();
    let broadcast = p.addr().is4().then(|| {
        let b: Vec<u8> = network
            .addr()
            .as_slice()
            .iter()
            .zip(mask)
            .map(|(a, m)| a | !m)
            .collect();
        Addr::from_slice(&b).map_or_else(String::new, |a| a.to_string())
    });
    Ok(ParsedCidr {
        prefix_mask: Addr::from_slice(mask).map_or_else(String::new, |a| a.to_string()),
        prefix_len: p.bits(),
        prefix_addr: network.addr().to_string(),
        broadcast_addr: broadcast,
    })
}
