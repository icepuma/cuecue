//! `SplitHostPort`, `JoinHostPort` (Go's `net`) and `FQDN` (Go's `idna` lookup profile).

use crate::StdError;

/// `SplitHostPort(s)`: `[host, port]`.
pub fn split_host_port(s: &str) -> Result<[&str; 2], StdError> {
    let err = |why: &str| {
        let msg = if s.is_empty() {
            why.to_owned()
        } else {
            format!("address {s}: {why}")
        };
        Err(StdError::new(msg))
    };
    let Some(i) = s.rfind(':') else {
        return err("missing port in address");
    };
    let (host, j, k);
    if s.starts_with('[') {
        let Some(end) = s.find(']') else {
            return err("missing ']' in address");
        };
        if end + 1 == s.len() {
            return err("missing port in address");
        } else if end + 1 != i {
            if s.as_bytes()[end + 1] == b':' {
                return err("too many colons in address");
            }
            return err("missing port in address");
        }
        (host, j, k) = (&s[1..end], 1, end + 1);
    } else {
        host = &s[..i];
        if host.contains(':') {
            return err("too many colons in address");
        }
        (j, k) = (0, 0);
    }
    if s[j..].contains('[') {
        return err("unexpected '[' in address");
    }
    if s[k..].contains(']') {
        return err("unexpected ']' in address");
    }
    Ok([host, &s[i + 1..]])
}

/// `JoinHostPort(host, port)`, after the evaluator has rendered both as text.
pub fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// `FQDN(s)`: whether `s` is ASCII and, without one trailing dot, passes Go's `idna` lookup
/// profile (`MapForLookup`, `VerifyDNSLength`).
pub fn fqdn(s: &str) -> bool {
    s.is_ascii() && super::idna::lookup_to_ascii_ok(s.strip_suffix('.').unwrap_or(s))
}
