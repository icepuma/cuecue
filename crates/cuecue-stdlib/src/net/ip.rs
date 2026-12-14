//! Go's `net/netip` `Addr` and `Prefix`: parsing, formatting and classification.

use crate::StdError;
use crate::net::quote;
use std::cmp::Ordering;
use std::fmt::{self, Write as _};

/// An IPv4 or IPv6 address (IPv6 possibly with a zone), like Go's `netip.Addr`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Addr {
    /// The address as 16 bytes; IPv4 addresses are stored IPv4-mapped.
    bytes: [u8; 16],
    v4: bool,
    zone: String,
}

const V4_MAPPED: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];

impl Addr {
    pub fn from4(b: [u8; 4]) -> Self {
        let mut bytes = [0; 16];
        bytes[..12].copy_from_slice(&V4_MAPPED);
        bytes[12..].copy_from_slice(&b);
        Self {
            bytes,
            v4: true,
            zone: String::new(),
        }
    }

    pub fn from16(bytes: [u8; 16]) -> Self {
        Self {
            bytes,
            v4: false,
            zone: String::new(),
        }
    }

    /// Go's `netip.AddrFromSlice`: 4 bytes are IPv4, 16 are IPv6.
    pub fn from_slice(b: &[u8]) -> Option<Self> {
        if let Ok(b) = <[u8; 4]>::try_from(b) {
            Some(Self::from4(b))
        } else {
            <[u8; 16]>::try_from(b).ok().map(Self::from16)
        }
    }

    pub fn is4(&self) -> bool {
        self.v4
    }

    pub fn is6(&self) -> bool {
        !self.v4
    }

    pub fn is4in6(&self) -> bool {
        !self.v4 && self.bytes[..12] == V4_MAPPED
    }

    pub fn zone(&self) -> &str {
        &self.zone
    }

    pub fn bit_len(&self) -> u32 {
        if self.v4 { 32 } else { 128 }
    }

    /// The 4 or 16 bytes of the address (Go's `AsSlice`).
    pub fn as_slice(&self) -> &[u8] {
        if self.v4 {
            &self.bytes[12..]
        } else {
            &self.bytes
        }
    }

    /// The 16-byte form (Go's `As16`).
    pub fn as16(&self) -> [u8; 16] {
        self.bytes
    }

    /// The IPv4 form of an IPv4 or IPv4-mapped address (Go's `Unmap`), else `self`.
    fn unmapped(&self) -> (bool, &[u8]) {
        (self.v4 || self.is4in6(), self.as_slice())
    }

    fn v4_octets(&self) -> Option<[u8; 4]> {
        let (v4, _) = self.unmapped();
        v4.then(|| {
            [
                self.bytes[12],
                self.bytes[13],
                self.bytes[14],
                self.bytes[15],
            ]
        })
    }

    fn u16_at(&self, i: usize) -> u16 {
        u16::from_be_bytes([self.bytes[2 * i], self.bytes[2 * i + 1]])
    }

    pub fn is_loopback(&self) -> bool {
        match self.v4_octets() {
            Some(o) => o[0] == 127,
            None => u128::from_be_bytes(self.bytes) == 1,
        }
    }

    pub fn is_multicast(&self) -> bool {
        match self.v4_octets() {
            Some(o) => o[0] & 0xf0 == 0xe0,
            None => self.bytes[0] == 0xff,
        }
    }

    pub fn is_interface_local_multicast(&self) -> bool {
        self.is6() && !self.is4in6() && self.u16_at(0) & 0xff0f == 0xff01
    }

    pub fn is_link_local_multicast(&self) -> bool {
        match self.v4_octets() {
            Some(o) => o[..3] == [224, 0, 0],
            None => self.u16_at(0) & 0xff0f == 0xff02,
        }
    }

    pub fn is_link_local_unicast(&self) -> bool {
        match self.v4_octets() {
            Some(o) => o[..2] == [169, 254],
            None => self.u16_at(0) & 0xffc0 == 0xfe80,
        }
    }

    pub fn is_global_unicast(&self) -> bool {
        if let Some(o) = self.v4_octets()
            && (o == [0; 4] || o == [255; 4])
        {
            return false;
        }
        let v6_unspecified =
            self.is6() && !self.is4in6() && self.bytes == [0; 16] && self.zone.is_empty();
        !v6_unspecified
            && !self.is_loopback()
            && !self.is_multicast()
            && !self.is_link_local_unicast()
    }

    pub fn is_unspecified(&self) -> bool {
        self.zone.is_empty()
            && if self.v4 {
                self.bytes[12..] == [0; 4]
            } else {
                self.bytes == [0; 16]
            }
    }

    /// Go's `Addr.Compare`: by family, then bytes, then zone.
    pub fn compare(&self, other: &Self) -> Ordering {
        self.bit_len()
            .cmp(&other.bit_len())
            .then(self.bytes.cmp(&other.bytes))
            .then_with(|| self.zone.cmp(&other.zone))
    }

    /// The address with all but the first `bits` bits cleared and no zone.
    fn masked(&self, bits: u32) -> Self {
        let bits = if self.v4 { bits + 96 } else { bits };
        let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
        Self {
            bytes: (u128::from_be_bytes(self.bytes) & mask).to_be_bytes(),
            v4: self.v4,
            zone: String::new(),
        }
    }
}

fn write_v4(f: &mut fmt::Formatter<'_>, o: &[u8]) -> fmt::Result {
    write!(f, "{}.{}.{}.{}", o[0], o[1], o[2], o[3])
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.v4 {
            return write_v4(f, &self.bytes[12..]);
        }
        if self.is4in6() {
            f.write_str("::ffff:")?;
            write_v4(f, &self.bytes[12..])?;
        } else {
            // The longest run of at least two zero groups becomes `::` (the first, on ties).
            let (mut zs, mut ze) = (8, 8);
            for i in 0..8 {
                let j = (i..8).find(|&j| self.u16_at(j) != 0).unwrap_or(8);
                if j - i >= 2 && j - i > ze - zs {
                    (zs, ze) = (i, j);
                }
            }
            let mut i = 0;
            while i < 8 {
                if i == zs {
                    f.write_str("::")?;
                    i = ze;
                    if i >= 8 {
                        break;
                    }
                } else if i > 0 {
                    f.write_str(":")?;
                }
                write!(f, "{:x}", self.u16_at(i))?;
                i += 1;
            }
        }
        if !self.zone.is_empty() {
            write!(f, "%{}", self.zone)?;
        }
        Ok(())
    }
}

fn addr_error(input: &[u8], msg: &str, at: Option<&[u8]>) -> StdError {
    let mut s = format!("ParseAddr({}): {msg}", quote(input));
    if let Some(at) = at.filter(|a| !a.is_empty()) {
        let _ = write!(s, " (at {})", quote(at));
    }
    StdError::new(s)
}

/// Go's `netip.ParseAddr`.
pub fn parse_addr(s: &[u8]) -> Result<Addr, StdError> {
    for &c in s {
        match c {
            b'.' => return parse_v4_fields(s, s).map(Addr::from4),
            b':' => return parse_v6(s),
            b'%' => return Err(addr_error(s, "missing IPv6 address", None)),
            _ => {}
        }
    }
    Err(addr_error(s, "unable to parse IP", None))
}

/// Go's `parseIPv4Fields` over `s`, a suffix of the whole input `input`.
fn parse_v4_fields(input: &[u8], s: &[u8]) -> Result<[u8; 4], StdError> {
    let mut fields = [0u8; 4];
    let (mut val, mut pos, mut dig_len) = (0u32, 0, 0);
    for (i, &c) in s.iter().enumerate() {
        match c {
            b'0'..=b'9' => {
                if dig_len == 1 && val == 0 {
                    return Err(addr_error(
                        input,
                        "IPv4 field has octet with leading zero",
                        None,
                    ));
                }
                val = val * 10 + u32::from(c - b'0');
                dig_len += 1;
                if val > 255 {
                    return Err(addr_error(input, "IPv4 field has value >255", None));
                }
            }
            b'.' => {
                if i == 0 || i == s.len() - 1 || s[i - 1] == b'.' {
                    return Err(addr_error(
                        input,
                        "IPv4 field must have at least one digit",
                        Some(&s[i..]),
                    ));
                }
                if pos == 3 {
                    return Err(addr_error(input, "IPv4 address too long", None));
                }
                fields[pos] = u8::try_from(val).unwrap_or_default();
                pos += 1;
                val = 0;
                dig_len = 0;
            }
            _ => return Err(addr_error(input, "unexpected character", Some(&s[i..]))),
        }
    }
    if pos < 3 {
        return Err(addr_error(input, "IPv4 address too short", None));
    }
    fields[3] = u8::try_from(val).unwrap_or_default();
    Ok(fields)
}

/// Go's `parseIPv6`.
#[allow(clippy::too_many_lines)] // mirrors Go's parseIPv6
fn parse_v6(input: &[u8]) -> Result<Addr, StdError> {
    let mut s = input;
    let mut zone: &[u8] = &[];
    if let Some(i) = s.iter().position(|&c| c == b'%') {
        (s, zone) = (&s[..i], &s[i + 1..]);
        if zone.is_empty() {
            return Err(addr_error(input, "zone must be a non-empty string", None));
        }
    }
    let with_zone = |bytes| Addr {
        bytes,
        v4: false,
        zone: String::from_utf8_lossy(zone).into_owned(),
    };
    let mut ip = [0u8; 16];
    let mut ellipsis: Option<usize> = None;
    if s.starts_with(b"::") {
        ellipsis = Some(0);
        s = &s[2..];
        if s.is_empty() {
            return Ok(with_zone(ip));
        }
    }
    let mut i = 0;
    while i < 16 {
        let mut off = 0;
        let mut acc = 0u32;
        while off < s.len() {
            let Some(d) = char::from(s[off]).to_digit(16) else {
                break;
            };
            acc = (acc << 4) + d;
            if off > 3 {
                return Err(addr_error(
                    input,
                    "each group must have 4 or less digits",
                    Some(s),
                ));
            }
            if acc > 0xffff {
                return Err(addr_error(input, "IPv6 field has value >=2^16", Some(s)));
            }
            off += 1;
        }
        if off == 0 {
            return Err(addr_error(
                input,
                "each colon-separated field must have at least one digit",
                Some(s),
            ));
        }
        if s.get(off) == Some(&b'.') {
            if ellipsis.is_none() && i != 12 {
                return Err(addr_error(
                    input,
                    "embedded IPv4 address must replace the final 2 fields of the address",
                    Some(s),
                ));
            }
            if i + 4 > 16 {
                return Err(addr_error(
                    input,
                    "too many hex fields to fit an embedded IPv4 at the end of the address",
                    Some(s),
                ));
            }
            ip[i..i + 4].copy_from_slice(&parse_v4_fields(input, s)?);
            s = &[];
            i += 4;
            break;
        }
        ip[i..i + 2].copy_from_slice(&u16::try_from(acc).unwrap_or_default().to_be_bytes());
        i += 2;
        s = &s[off..];
        if s.is_empty() {
            break;
        }
        if s[0] != b':' {
            return Err(addr_error(
                input,
                "unexpected character, want colon",
                Some(s),
            ));
        } else if s.len() == 1 {
            return Err(addr_error(
                input,
                "colon must be followed by more characters",
                Some(s),
            ));
        }
        s = &s[1..];
        if s[0] == b':' {
            if ellipsis.is_some() {
                return Err(addr_error(input, "multiple :: in address", Some(s)));
            }
            ellipsis = Some(i);
            s = &s[1..];
            if s.is_empty() {
                break;
            }
        }
    }
    if !s.is_empty() {
        return Err(addr_error(input, "trailing garbage after address", Some(s)));
    }
    if i < 16 {
        let Some(e) = ellipsis else {
            return Err(addr_error(input, "address string too short", None));
        };
        let n = 16 - i;
        ip.copy_within(e..i, e + n);
        ip[e..e + n].fill(0);
    } else if ellipsis.is_some() {
        return Err(addr_error(
            input,
            "the :: must expand to at least one field of zeros",
            None,
        ));
    }
    Ok(with_zone(ip))
}

/// An address and a prefix length, like Go's `netip.Prefix` (never zoned).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Prefix {
    addr: Addr,
    bits: u32,
}

impl Prefix {
    pub fn new(addr: &Addr, bits: u32) -> Self {
        Self {
            addr: Addr {
                zone: String::new(),
                ..addr.clone()
            },
            bits,
        }
    }

    pub fn addr(&self) -> &Addr {
        &self.addr
    }

    pub fn bits(&self) -> u32 {
        self.bits
    }

    /// The prefix with its host bits cleared.
    #[must_use]
    pub fn masked(&self) -> Self {
        Self {
            addr: self.addr.masked(self.bits),
            bits: self.bits,
        }
    }

    /// Go's `Prefix.Contains`: same family, no zone, same leading bits.
    pub fn contains(&self, ip: &Addr) -> bool {
        ip.zone.is_empty() && ip.v4 == self.addr.v4 && ip.masked(self.bits) == self.masked().addr
    }
}

impl fmt::Display for Prefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.bits)
    }
}

/// Go's `netip.ParsePrefix`.
pub fn parse_prefix(s: &[u8]) -> Result<Prefix, StdError> {
    let err = |msg: &str| StdError::new(format!("netip.ParsePrefix({}): {msg}", quote(s)));
    let Some(i) = s.iter().rposition(|&c| c == b'/') else {
        return Err(err("no '/'"));
    };
    let addr = parse_addr(&s[..i]).map_err(|e| err(e.message()))?;
    if !addr.zone.is_empty() {
        return Err(err("IPv6 zones cannot be present in a prefix"));
    }
    let bits_str = &s[i + 1..];
    let bad_bits = || err(&format!("bad bits after slash: {}", quote(bits_str)));
    if bits_str.len() > 1 && !(b'1'..=b'9').contains(&bits_str[0]) {
        return Err(bad_bits());
    }
    // Go's `strconv.Atoi`; a lone sign or out-of-range value is a syntax error here too.
    let bits: i64 = std::str::from_utf8(bits_str)
        .ok()
        .and_then(|b| b.parse().ok())
        .ok_or_else(bad_bits)?;
    if bits < 0 || bits > i64::from(addr.bit_len()) {
        return Err(err("prefix length out of range"));
    }
    Ok(Prefix::new(&addr, u32::try_from(bits).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format() {
        for s in [
            "1.2.3.4",
            "::",
            "::1",
            "1::",
            "1:0:0:2::3",
            "::ffff:1.2.3.4",
            "fe80::1%eth0",
            "1:2:3:4:5:6:7:8",
        ] {
            assert_eq!(parse_addr(s.as_bytes()).expect("valid").to_string(), s);
        }
        assert_eq!(
            parse_prefix(b"10.1.2.3/8")
                .expect("valid")
                .masked()
                .to_string(),
            "10.0.0.0/8"
        );
    }
}
