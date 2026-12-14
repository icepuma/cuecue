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

/// The preview lexer's token type. Keys use this type directly. Plain string
/// values get a second pass through CUE's arbitrary-precision number rules.
pub(super) fn goccy_token(s: &str) -> &'static str {
    match s {
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => return BOOL,
        "" | "~" | "null" | "Null" | "NULL" => return NULL,
        ".nan" | ".NaN" | ".NAN" | ".inf" | ".Inf" | ".INF" | "-.inf" | "-.Inf" | "-.INF" => {
            return FLOAT;
        }
        _ if !s.starts_with(|c: char| c.is_ascii_digit() || "+-.".contains(c)) => return STR,
        _ => {}
    }
    // token.ToNumber removes a plus, then a minus, in order.
    let digits = s.strip_prefix('+').unwrap_or(s);
    let digits = digits.strip_prefix('-').unwrap_or(digits);
    let plain;
    let digits = if digits.contains('_') {
        plain = digits.replace('_', "");
        plain.as_str()
    } else {
        digits
    };
    let negative = s.starts_with('-');
    let (radix, digits) = match digits.get(..2) {
        Some("0x") => (16, &digits[2..]),
        Some("0b") => (2, &digits[2..]),
        Some("0o") => (8, &digits[2..]),
        _ if digits.contains('.') => {
            return if (!negative || !digits.starts_with(['+', '-'])) && parses_finite(digits) {
                FLOAT
            } else {
                STR
            };
        }
        Some(_) if digits.starts_with('0') => (8, digits),
        _ => (10, digits),
    };
    if !digits.starts_with('+')
        && u64::from_str_radix(digits, radix).is_ok_and(|v| !negative || v <= 1 << 63)
    {
        INT
    } else {
        STR
    }
}

/// CUE's preview scalarString: include unbounded integers and exponents,
/// but keep broken octals and uppercase base prefixes as strings.
pub(super) fn goccy_string(s: &str) -> &'static str {
    if matches!(s, "+.inf" | "+.Inf" | "+.INF") {
        return FLOAT;
    }
    if !s.starts_with(|c: char| c.is_ascii_digit() || "+-.".contains(c)) {
        return STR;
    }
    let plain = s.replace('_', "");
    let unsigned = plain.strip_prefix(['+', '-']).unwrap_or(&plain);
    if !matches!(unsigned.get(..2), Some("0X" | "0O" | "0B")) && is_plain_int(unsigned) {
        INT
    } else if plain.contains(['.', 'e', 'E']) && is_yaml_style_float(&plain) {
        FLOAT
    } else {
        STR
    }
}

/// Go's `strconv.ParseFloat` succeeds (no range error).
fn parses_finite(s: &str) -> bool {
    s.parse::<f64>().is_ok_and(f64::is_finite)
}

/// `^[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?$`
pub fn is_yaml_style_float(s: &str) -> bool {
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
    is_plain_int(s.strip_prefix(['+', '-']).unwrap_or(&s))
}

fn is_plain_int(mut s: &str) -> bool {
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

/// Check the literal type before decimal conversion, as YAML's `IntExpr` and `FloatExpr` do.
pub(super) fn parse_num(s: &str) -> Result<bool, String> {
    cuecue_num::scan_literal(s)
        .map(|literal| literal.is_float())
        .map_err(|err| err.to_string())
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
