//! `URL`, `AbsURL` and the escaping functions: Go's `net/url` (Go 1.27, strict colons in
//! `http(s)` hosts).

use crate::StdError;
use crate::net::{ip::parse_addr, quote};
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    PathSegment,
    Host,
    Zone,
    UserPassword,
    QueryComponent,
    Fragment,
}

/// Go's `shouldEscape`.
fn should_escape(c: u8, mode: Mode) -> bool {
    if c.is_ascii_alphanumeric() {
        return false;
    }
    if matches!(mode, Mode::Host | Mode::Zone)
        && matches!(
            c,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'['
                | b']'
                | b'<'
                | b'>'
                | b'"'
        )
    {
        return false;
    }
    match c {
        b'-' | b'_' | b'.' | b'~' => return false,
        b'$' | b'&' | b'+' | b',' | b'/' | b':' | b';' | b'=' | b'?' | b'@' => match mode {
            Mode::Path => return c == b'?',
            Mode::PathSegment => return matches!(c, b'/' | b';' | b',' | b'?'),
            Mode::UserPassword => return matches!(c, b'@' | b'/' | b'?' | b':'),
            Mode::QueryComponent => return true,
            Mode::Fragment => return false,
            Mode::Host | Mode::Zone => {}
        },
        _ => {}
    }
    !(mode == Mode::Fragment && matches!(c, b'!' | b'(' | b')' | b'*'))
}

fn unhex(c: u8) -> u8 {
    char::from(c)
        .to_digit(16)
        .and_then(|d| u8::try_from(d).ok())
        .unwrap_or(0)
}

/// Go's `unescape`.
#[allow(clippy::many_single_char_names)] // mirrors Go's unescape
fn unescape(s: &str, mode: Mode) -> Result<Cow<'_, str>, StdError> {
    let b = s.as_bytes();
    let escape_err = |e: &[u8]| StdError::new(format!("invalid URL escape {}", quote(e)));
    let (mut n, mut has_plus) = (0, false);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                n += 1;
                if i + 2 >= b.len()
                    || !b[i + 1].is_ascii_hexdigit()
                    || !b[i + 2].is_ascii_hexdigit()
                {
                    return Err(escape_err(&b[i..b.len().min(i + 3)]));
                }
                let esc = &b[i..i + 3];
                if mode == Mode::Host && unhex(b[i + 1]) < 8 && esc != b"%25" {
                    return Err(escape_err(esc));
                }
                if mode == Mode::Zone {
                    let v = unhex(b[i + 1]) << 4 | unhex(b[i + 2]);
                    if esc != b"%25" && v != b' ' && should_escape(v, Mode::Host) {
                        return Err(escape_err(esc));
                    }
                }
                i += 3;
            }
            b'+' => {
                has_plus = mode == Mode::QueryComponent;
                i += 1;
            }
            c => {
                if matches!(mode, Mode::Host | Mode::Zone) && c < 0x80 && should_escape(c, mode) {
                    return Err(StdError::new(format!(
                        "invalid character {} in host name",
                        quote(&b[i..=i])
                    )));
                }
                i += 1;
            }
        }
    }
    if n == 0 && !has_plus {
        return Ok(Cow::Borrowed(s));
    }
    let mut t = Vec::with_capacity(b.len() - 2 * n);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                t.push(unhex(b[i + 1]) << 4 | unhex(b[i + 2]));
                i += 2;
            }
            b'+' if mode == Mode::QueryComponent => t.push(b' '),
            c => t.push(c),
        }
        i += 1;
    }
    Ok(Cow::Owned(String::from_utf8_lossy(&t).into_owned()))
}

/// Go's `escape`.
fn escape(s: &str, mode: Mode) -> Cow<'_, str> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    if !s.bytes().any(|c| should_escape(c, mode)) {
        return Cow::Borrowed(s);
    }
    let mut t = String::with_capacity(s.len() + 8);
    for c in s.bytes() {
        if c == b' ' && mode == Mode::QueryComponent {
            t.push('+');
        } else if should_escape(c, mode) {
            t.push('%');
            t.push(char::from(HEX[usize::from(c >> 4)]));
            t.push(char::from(HEX[usize::from(c & 15)]));
        } else {
            t.push(char::from(c));
        }
    }
    Cow::Owned(t)
}

/// `PathEscape(s)`.
pub fn path_escape(s: &str) -> Cow<'_, str> {
    escape(s, Mode::PathSegment)
}

/// `PathUnescape(s)`.
pub fn path_unescape(s: &str) -> Result<Cow<'_, str>, StdError> {
    unescape(s, Mode::PathSegment)
}

/// `QueryEscape(s)`.
pub fn query_escape(s: &str) -> Cow<'_, str> {
    escape(s, Mode::QueryComponent)
}

/// `QueryUnescape(s)`.
pub fn query_unescape(s: &str) -> Result<Cow<'_, str>, StdError> {
    unescape(s, Mode::QueryComponent)
}

/// `URL(s)`: whether Go's `url.Parse` accepts `s`.
pub fn url(s: &str) -> Result<bool, StdError> {
    parse(s).map(|_| true)
}

/// `AbsURL(s)`: like [`url`], and the URL must have a scheme.
pub fn abs_url(s: &str) -> Result<bool, StdError> {
    if parse(s)? {
        Ok(true)
    } else {
        Err(StdError::new("URL is not absolute"))
    }
}

/// Go's `url.Parse`; returns whether the URL has a scheme.
fn parse(raw: &str) -> Result<bool, StdError> {
    let (u, frag) = raw.split_once('#').unwrap_or((raw, ""));
    let err = |url: &str, e: StdError| {
        StdError::new(format!("parse {}: {}", quote(url.as_bytes()), e.message()))
    };
    let abs = parse_no_frag(u).map_err(|e| err(u, e))?;
    if !frag.is_empty() {
        unescape(frag, Mode::Fragment).map_err(|e| err(raw, e))?;
    }
    Ok(abs)
}

/// Go's `getScheme`: `(scheme, rest)`.
fn get_scheme(raw: &str) -> Result<(&str, &str), StdError> {
    for (i, c) in raw.bytes().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' if i > 0 => {}
            b':' if i == 0 => return Err(StdError::new("missing protocol scheme")),
            b':' => return Ok((&raw[..i], &raw[i + 1..])),
            _ => return Ok(("", raw)),
        }
    }
    Ok(("", raw))
}

/// Go's `parse(rawURL, viaRequest=false)`.
fn parse_no_frag(raw: &str) -> Result<bool, StdError> {
    if raw.bytes().any(|b| b < b' ' || b == 0x7f) {
        return Err(StdError::new("net/url: invalid control character in URL"));
    }
    if raw == "*" {
        return Ok(false);
    }
    let (scheme, rest) = get_scheme(raw)?;
    let scheme = scheme.to_ascii_lowercase();
    let mut rest = if rest.ends_with('?') && rest.matches('?').count() == 1 {
        &rest[..rest.len() - 1]
    } else {
        rest.split_once('?').map_or(rest, |(r, _)| r)
    };
    if !rest.starts_with('/') {
        if !scheme.is_empty() {
            return Ok(true); // opaque
        }
        if rest.split('/').next().is_some_and(|seg| seg.contains(':')) {
            return Err(StdError::new(
                "first path segment in URL cannot contain colon",
            ));
        }
    }
    if (!scheme.is_empty() || !rest.starts_with("///")) && rest.starts_with("//") {
        let authority = &rest[2..];
        let (authority, path) = authority
            .find('/')
            .map_or((authority, ""), |i| authority.split_at(i));
        parse_authority(&scheme, authority)?;
        rest = path;
    }
    unescape(rest, Mode::Path)?;
    Ok(!scheme.is_empty())
}

fn parse_authority(scheme: &str, authority: &str) -> Result<(), StdError> {
    let at = authority.rfind('@');
    parse_host(scheme, at.map_or(authority, |i| &authority[i + 1..]))?;
    let Some(i) = at else { return Ok(()) };
    let userinfo = &authority[..i];
    let valid = userinfo.bytes().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'-' | b'.'
                    | b'_'
                    | b':'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b'%'
                    | b'@'
            )
    });
    if !valid {
        return Err(StdError::new("net/url: invalid userinfo"));
    }
    match userinfo.split_once(':') {
        None => unescape(userinfo, Mode::UserPassword).map(drop),
        Some((user, pass)) => {
            unescape(user, Mode::UserPassword)?;
            unescape(pass, Mode::UserPassword).map(drop)
        }
    }
}

fn valid_optional_port(port: &str) -> bool {
    port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()))
}

fn bad_port(port: &str) -> StdError {
    StdError::new(format!(
        "invalid port {} after host",
        quote(port.as_bytes())
    ))
}

fn parse_host(scheme: &str, host: &str) -> Result<(), StdError> {
    match host.rfind('[') {
        Some(i) if i > 0 => return Err(StdError::new("invalid IP-literal")),
        Some(_) => {
            let Some(close) = host.rfind(']') else {
                return Err(StdError::new("missing ']' in host"));
            };
            let colon_port = &host[close + 1..];
            if !valid_optional_port(colon_port) {
                return Err(bad_port(colon_port));
            }
            unescape(colon_port, Mode::Host)?;
            let hostname = &host[1..close];
            let unescaped = match hostname.find("%25") {
                Some(z) => {
                    let host_part = unescape(&hostname[..z], Mode::Host)?;
                    format!("{host_part}{}", unescape(&hostname[z..], Mode::Zone)?)
                }
                None => unescape(hostname, Mode::Host)?.into_owned(),
            };
            let addr = parse_addr(unescaped.as_bytes())
                .map_err(|e| StdError::new(format!("invalid host: {}", e.message())))?;
            if addr.is4() {
                return Err(StdError::new("invalid IP-literal"));
            }
            return Ok(());
        }
        None => {
            if let Some(mut i) = host.find(':') {
                let last = host.rfind(':').unwrap_or(i);
                if last != i && scheme != "http" && scheme != "https" {
                    i = last;
                }
                if !valid_optional_port(&host[i..]) {
                    return Err(bad_port(&host[i..]));
                }
            }
        }
    }
    unescape(host, Mode::Host).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes() {
        assert_eq!(query_escape("a b/c?"), "a+b%2Fc%3F");
        assert_eq!(path_escape("a b/c"), "a%20b%2Fc");
        assert_eq!(query_unescape("a+b%2f").expect("valid"), "a b/");
        assert!(url("http://[::1]:80/x?y#z").expect("valid"));
        assert!(abs_url("/relative").is_err());
    }
}
