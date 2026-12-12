//! Tag resolution: go-yaml v3's `resolve` for plain scalars, plus the number rules of CUE's
//! YAML decoder (`internal/encoding/yaml`, `yamlbase`) and CUE's `literal.ParseNum` checks.

pub(crate) const NULL: &str = "!!null";
pub(crate) const BOOL: &str = "!!bool";
pub(crate) const STR: &str = "!!str";
pub(crate) const INT: &str = "!!int";
pub(crate) const FLOAT: &str = "!!float";
pub(crate) const MERGE: &str = "!!merge";

/// go-yaml's `shortTag`.
pub(crate) fn short_tag(tag: &str) -> String {
    match tag.strip_prefix("tag:yaml.org,2002:") {
        Some(rest) => format!("!!{rest}"),
        None => tag.to_string(),
    }
}

/// go-yaml's `resolve("", s)`: the implicit tag of an untagged plain scalar.
pub(crate) fn resolve(s: &str) -> &'static str {
    match s {
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => return BOOL,
        "" | "~" | "null" | "Null" | "NULL" => return NULL,
        ".nan" | ".NaN" | ".NAN" | ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF"
        | "-.inf" | "-.Inf" | "-.INF" => return FLOAT,
        "<<" => return MERGE,
        _ => {}
    }
    match s.as_bytes()[0] {
        b'.' => {
            if is_yaml_style_float(s) && parses_finite(s) {
                return FLOAT;
            }
        }
        b'+' | b'-' | b'0'..=b'9' => {
            let plain: String = s.chars().filter(|&c| c != '_').collect();
            if go_parse_int(&plain) {
                return INT;
            }
            if is_yaml_style_float(&plain) && parses_finite(&plain) {
                return FLOAT;
            }
        }
        _ => {}
    }
    STR
}

/// Go's `strconv.ParseFloat` succeeds (no range error).
fn parses_finite(s: &str) -> bool {
    s.parse::<f64>().is_ok_and(f64::is_finite)
}

/// `^[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?$`
fn is_yaml_style_float(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let digits = |i: &mut usize| {
        let st = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - st
    };
    if b.get(i) == Some(&b'.') {
        i += 1;
        if digits(&mut i) == 0 {
            return false;
        }
    } else {
        if digits(&mut i) == 0 {
            return false;
        }
        if b.get(i) == Some(&b'.') {
            i += 1;
            digits(&mut i);
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// `strconv.ParseInt(s, 0, 64)` or `strconv.ParseUint(s, 0, 64)` succeeds.
fn go_parse_int(s: &str) -> bool {
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'+') => (1, &s[1..]),
        Some(b'-') => (-1, &s[1..]),
        _ => (0, s),
    };
    let (radix, digits) = match rest.get(..2) {
        Some("0x" | "0X") => (16, &rest[2..]),
        Some("0o" | "0O") => (8, &rest[2..]),
        Some("0b" | "0B") => (2, &rest[2..]),
        _ if rest.len() > 1 && rest.starts_with('0') => (8, &rest[1..]),
        _ => (10, rest),
    };
    if digits.is_empty() {
        return false;
    }
    let Ok(mag) = u128::from_str_radix(digits, radix) else {
        return false;
    };
    if digits.starts_with(['+', '-']) {
        return false;
    }
    match sign {
        0 => mag <= u128::from(u64::MAX),
        1 => mag <= i64::MAX as u128,
        _ => mag <= 1u128 << 63,
    }
}

/// CUE's `isBigInt`: go-yaml would read `s` as an integer if it had no 64-bit limit.
pub(crate) fn is_big_int(s: &str) -> bool {
    if s.is_empty() || !b"+-0123456789".contains(&s.as_bytes()[0]) {
        return false;
    }
    let s: String = s.chars().filter(|&c| c != '_').collect();
    let mut s = s.as_str();
    if s.starts_with(['+', '-']) {
        s = &s[1..];
    }
    let mut digits = "0123456789";
    if s.len() > 1 && s.starts_with('0') {
        match s.as_bytes()[1] {
            b'x' | b'X' => (digits, s) = ("0123456789abcdefABCDEF", &s[2..]),
            b'b' | b'B' => (digits, s) = ("01", &s[2..]),
            b'o' | b'O' => (digits, s) = ("01234567", &s[2..]),
            _ => digits = "01234567",
        }
    }
    !s.is_empty() && s.trim_matches(|c| digits.contains(c)).is_empty()
}

/// `^[-+]?0[0-9_]+$`
pub(crate) fn is_any_octal_yaml11(s: &str) -> bool {
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    s.len() > 1 && s.starts_with('0') && s[1..].bytes().all(|c| c.is_ascii_digit() || c == b'_')
}

/// CUE's `YAML11OctalToCUE`: `0777` becomes `0o777`; `None` when unchanged.
pub(crate) fn yaml11_octal_to_cue(v: &str) -> Option<String> {
    let (sign, digits) = match v.strip_prefix(['+', '-']) {
        Some(d) => (&v[..1], d),
        None => ("", v),
    };
    match digits.strip_prefix('0') {
        Some(rest)
            if !rest.is_empty()
                && rest
                    .bytes()
                    .all(|c| (b'0'..=b'7').contains(&c) || c == b'_') =>
        {
            Some(format!("{sign}0o{rest}"))
        }
        _ => None,
    }
}

/// CUE's `literal.ParseNum`: `Ok(is_float)` or the error message.
#[allow(clippy::too_many_lines)] // a direct port
pub(crate) fn parse_num(s: &str) -> Result<bool, String> {
    let b = s.as_bytes();
    let q = crate::json::scanner::go_quote(s);
    let mut i = 0;
    if b.is_empty() {
        return Err(format!("invalid number {q}"));
    }
    if matches!(b[0], b'-' | b'+') {
        i += 1;
    }
    let ch = |i: usize| b.get(i).copied().unwrap_or(0);
    if b.contains(&0) {
        return Err("illegal character NUL".into());
    }
    // Scans digits of `base` with `_` separators; returns (has_digit, ok).
    let mantissa = |i: &mut usize, base: u32| -> (bool, bool) {
        let mut has = false;
        let mut last = 0u8;
        let mut ok = true;
        while let Some(c) = b.get(*i).copied() {
            let valid = c == b'_' || char::from(c).to_digit(16).is_some_and(|d| d < base);
            if !valid {
                break;
            }
            if last == b'_' && c == b'_' {
                ok = false;
            }
            has |= c != b'_';
            last = c;
            *i += 1;
        }
        (has, ok && last != b'_')
    };
    let mut is_float = false;
    let sep_err = || "illegal '_' in number".to_string();
    if ch(i) == b'.' {
        i += 1;
        is_float = true;
        let (has, ok) = mantissa(&mut i, 10);
        if !has {
            return Err(format!("illegal fraction {q}"));
        }
        if !ok {
            return Err(sep_err());
        }
    } else if ch(i) == b'0' && matches!(ch(i + 1), b'x' | b'X' | b'b' | b'o') {
        let (base, name) = match ch(i + 1) {
            b'b' => (2, "binary"),
            b'o' => (8, "octal"),
            _ => (16, "hexadecimal"),
        };
        i += 2;
        let (has, ok) = mantissa(&mut i, base);
        if !has {
            return Err(format!("illegal {name} number {q}"));
        }
        if !ok {
            return Err(sep_err());
        }
        return if i == b.len() {
            Ok(false)
        } else {
            Err(format!("illegal number {q}"))
        };
    } else {
        let lead_zero = ch(i) == b'0';
        let (has, ok) = mantissa(&mut i, 10);
        if !has {
            return Err(format!("illegal number start {q}"));
        }
        if !ok {
            return Err(sep_err());
        }
        if ch(i) == b'.' {
            is_float = true;
            i += 1;
            if !mantissa(&mut i, 10).1 {
                return Err(sep_err());
            }
        } else if lead_zero
            && i > 1 + usize::from(matches!(b[0], b'-' | b'+'))
            && !matches!(ch(i), b'e' | b'E')
        {
            return Err(format!("illegal integer number {q}"));
        }
    }
    if matches!(ch(i), b'e' | b'E') {
        is_float = true;
        i += 1;
        if matches!(ch(i), b'-' | b'+') {
            i += 1;
        }
        let (has, ok) = mantissa(&mut i, 10);
        if !has {
            return Err(format!("illegal exponent {q}"));
        }
        if !ok {
            return Err(sep_err());
        }
    }
    if i < b.len() {
        return Err(format!("illegal number {q}"));
    }
    Ok(is_float)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves() {
        for (s, t) in [
            ("12", INT),
            ("-0x1F", INT),
            ("0o17", INT),
            ("017", INT),
            ("08", FLOAT),
            ("1_000", INT),
            ("1.5", FLOAT),
            (".5", FLOAT),
            ("1e400", STR),
            ("18446744073709551615", INT),
            ("18446744073709551616", FLOAT),
            ("-9223372036854775809", FLOAT),
            ("yes", STR),
            ("~", NULL),
            ("0x", STR),
            ("+.inf", FLOAT),
            ("1.2.3", STR),
        ] {
            assert_eq!(resolve(s), t, "{s}");
        }
        assert!(is_big_int("0xFFFFFFFFFFFFFFFFFFFF"));
        assert!(!is_big_int("08"));
        assert_eq!(yaml11_octal_to_cue("-0777").as_deref(), Some("-0o777"));
        assert_eq!(yaml11_octal_to_cue("01289.5"), None);
        assert_eq!(parse_num("1.5e3"), Ok(true));
        assert_eq!(parse_num("0o17"), Ok(false));
        assert_eq!(parse_num("abc"), Err("illegal number start \"abc\"".into()));
        assert_eq!(
            parse_num("012"),
            Err("illegal integer number \"012\"".into())
        );
    }
}
