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

/// `FQDN(s)`: whether `s` is an ASCII domain name that Go's `idna` lookup profile (STD3 rules,
/// hyphen checks, DNS length limits) accepts, ignoring one trailing dot.
pub fn fqdn(s: &str) -> bool {
    if !s.is_ascii() {
        return false;
    }
    let s = s.strip_suffix('.').unwrap_or(s);
    // Unicode 16 rules: an empty name, an empty label or a remaining root dot are all errors.
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    s.split('.').all(|label| {
        let label = label.to_ascii_lowercase();
        if let Some(enc) = label.strip_prefix("xn--") {
            return puny_label_ok(enc, label.len());
        }
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && hyphens_ok(label.as_bytes())
    })
}

/// UTS #46 `CheckHyphens` (V2, V3) over a label's UTF-8 bytes.
fn hyphens_ok(s: &[u8]) -> bool {
    !(s.len() > 4 && &s[2..4] == b"--") && s.first() != Some(&b'-') && s.last() != Some(&b'-')
}

/// An `xn--` label: valid Punycode decoding to a non-ASCII label that passes the label checks.
// ponytail: decoded labels are checked with `idna_valid`, a `char`-property approximation of the
// UTS #46 mapping table (no NFC check); exact for ordinary IDNs, can differ on exotic code points.
// Port the idna tables if that matters.
fn puny_label_ok(enc: &str, ascii_len: usize) -> bool {
    let Some(u) = puny_decode(enc.as_bytes()) else {
        return false;
    };
    if u.is_empty() {
        return false;
    }
    if u.is_ascii() {
        return false;
    }
    (1..=63).contains(&ascii_len) && hyphens_ok(u.as_bytes()) && u.chars().all(idna_valid)
}

/// Approximates UTS #46 status `valid` for a decoded code point: not mapped by case folding or a
/// compatibility decomposition, not a control, space or format character, not ASCII outside LDH.
fn idna_valid(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    }
    !(c.is_uppercase()
        || c.is_control()
        || c.is_whitespace()
        || matches!(c,
            '\u{a8}' | '\u{aa}' | '\u{ad}' | '\u{af}' | '\u{b2}'..='\u{b5}' | '\u{b8}'..='\u{be}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{2070}'..='\u{209f}' | '\u{2100}'..='\u{218f}' | '\u{2460}'..='\u{24ff}'
            | '\u{3300}'..='\u{33ff}' | '\u{e000}'..='\u{f8ff}' | '\u{f900}'..='\u{faff}'
            | '\u{fb00}'..='\u{fb4f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ff00}'..='\u{ffef}'
            | '\u{fff0}'..='\u{ffff}' | '\u{1d400}'..='\u{1d7ff}' | '\u{e0000}'..))
}

/// RFC 3492 Punycode decoding, following Go's `idna.decode`.
#[allow(clippy::many_single_char_names)] // mirrors Go's decode
fn puny_decode(enc: &[u8]) -> Option<String> {
    const BASE: i32 = 36;
    const TMIN: i32 = 1;
    const TMAX: i32 = 26;
    if enc.is_empty() {
        return Some(String::new());
    }
    let mut pos = enc.iter().rposition(|&c| c == b'-').map_or(0, |p| p + 1);
    if pos == 1 {
        return None;
    }
    if pos == enc.len() {
        return Some(String::from_utf8_lossy(&enc[..pos - 1]).into_owned());
    }
    let mut out: Vec<char> = if pos == 0 {
        Vec::new()
    } else {
        enc[..pos - 1].iter().map(|&b| char::from(b)).collect()
    };
    let (mut i, mut n, mut bias) = (0i32, 128i32, 72i32);
    while pos < enc.len() {
        let (old_i, mut w) = (i, 1i32);
        let mut k = BASE;
        loop {
            let c = *enc.get(pos)?;
            let digit = match c {
                b'0'..=b'9' => i32::from(c - b'0') + 26,
                b'a'..=b'z' => i32::from(c - b'a'),
                b'A'..=b'Z' => i32::from(c - b'A'),
                _ => return None,
            };
            pos += 1;
            i = i.checked_add(digit.checked_mul(w)?)?;
            let t = if k <= bias {
                TMIN
            } else if k >= bias + TMAX {
                TMAX
            } else {
                k - bias
            };
            if digit < t {
                break;
            }
            w = w.checked_mul(BASE - t)?;
            k += BASE;
        }
        if out.len() >= 1024 {
            return None;
        }
        let x = i32::try_from(out.len() + 1).ok()?;
        bias = adapt(i - old_i, x, old_i == 0);
        n = n.checked_add(i / x)?;
        i %= x;
        let c = char::from_u32(u32::try_from(n).ok()?)?;
        out.insert(usize::try_from(i).ok()?, c);
        i += 1;
    }
    Some(out.into_iter().collect())
}

fn adapt(delta: i32, num_points: i32, first: bool) -> i32 {
    let mut delta = if first { delta / 700 } else { delta / 2 };
    delta += delta / num_points;
    let mut k = 0;
    while delta > (36 - 1) * 26 / 2 {
        delta /= 36 - 1;
        k += 36;
    }
    k + (36 - 1 + 1) * delta / (delta + 38)
}
