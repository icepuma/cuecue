//! Layout-driven parsing (Go's `time.parse`).

#[allow(clippy::wildcard_imports)] // the `STD_*` layout codes
use super::*;
use crate::template::decode_rune;

/// Go's `time.ParseError`, rendered.
#[derive(Debug)]
pub(crate) struct ParseError<'a> {
    layout: &'a [u8],
    value: &'a [u8],
    layout_elem: &'a [u8],
    value_elem: &'a [u8],
    message: String,
}

impl std::fmt::Display for ParseError<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            write!(
                f,
                "parsing time {} as {}: cannot parse {} as {}",
                quote(self.value),
                quote(self.layout),
                quote(self.value_elem),
                quote(self.layout_elem)
            )
        } else {
            write!(f, "parsing time {}{}", quote(self.value), self.message)
        }
    }
}

/// The `time` package's private `quote`, which differs from `strconv.Quote`.
pub(crate) fn quote(s: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = String::with_capacity(s.len() + 2);
    buf.push('"');
    let mut i = 0;
    while i < s.len() {
        let (c, size) = decode_rune(&s[i..]);
        if c >= 0x80 || c < u32::from(b' ') {
            let width = if c == 0xFFFD {
                if i + 2 < s.len() && &s[i..i + 3] == "\u{FFFD}".as_bytes() {
                    3
                } else {
                    1
                }
            } else {
                size
            };
            for j in 0..width {
                let b = s[i + j];
                buf.push_str("\\x");
                buf.push(char::from(HEX[usize::from(b >> 4)]));
                buf.push(char::from(HEX[usize::from(b & 0xF)]));
            }
        } else {
            if c == u32::from(b'"') || c == u32::from(b'\\') {
                buf.push('\\');
            }
            buf.push(char::from(s[i]));
        }
        i += size;
    }
    buf.push('"');
    buf
}

fn get_num(s: &[u8], fixed: bool) -> Option<(i64, &[u8])> {
    if !is_digit(s, 0) {
        return None;
    }
    if !is_digit(s, 1) {
        if fixed {
            return None;
        }
        return Some((i64::from(s[0] - b'0'), &s[1..]));
    }
    Some((
        i64::from(s[0] - b'0') * 10 + i64::from(s[1] - b'0'),
        &s[2..],
    ))
}

fn get_num3(s: &[u8], fixed: bool) -> Option<(i64, &[u8])> {
    let mut n = 0;
    let mut i = 0;
    while i < 3 && is_digit(s, i) {
        n = n * 10 + i64::from(s[i] - b'0');
        i += 1;
    }
    if i == 0 || fixed && i != 3 {
        return None;
    }
    Some((n, &s[i..]))
}

fn cutspace(mut s: &[u8]) -> &[u8] {
    while let [b' ', rest @ ..] = s {
        s = rest;
    }
    s
}

fn skip<'a>(mut value: &'a [u8], mut prefix: &[u8]) -> Result<&'a [u8], &'a [u8]> {
    while let Some(&p) = prefix.first() {
        if p == b' ' {
            if value.first().is_some_and(|&c| c != b' ') {
                return Err(value);
            }
            prefix = cutspace(prefix);
            value = cutspace(value);
            continue;
        }
        if value.first() != Some(&p) {
            return Err(value);
        }
        prefix = &prefix[1..];
        value = &value[1..];
    }
    Ok(value)
}

/// Go's `leadingInt`: consumes `[0-9]*`, failing on overflow past 1<<63.
pub(crate) fn leading_int(s: &[u8]) -> Option<(u64, &[u8])> {
    let mut x: u64 = 0;
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        if x > (1 << 63) / 10 {
            return None;
        }
        x = x * 10 + u64::from(s[i] - b'0');
        if x > 1 << 63 {
            return None;
        }
        i += 1;
    }
    Some((x, &s[i..]))
}

/// Go's `atoi` (time package flavour).
pub(crate) fn atoi(mut s: &[u8]) -> Option<i64> {
    let mut neg = false;
    if let Some(&c) = s.first()
        && (c == b'-' || c == b'+')
    {
        neg = c == b'-';
        s = &s[1..];
    }
    let (q, rem) = leading_int(s)?;
    if !rem.is_empty() {
        return None;
    }
    let x = q.cast_signed();
    Some(if neg { x.wrapping_neg() } else { x })
}

fn comma_or_period(b: u8) -> bool {
    b == b'.' || b == b','
}

/// Returns (nanoseconds, range error).
fn parse_nanoseconds(value: &[u8], mut nbytes: usize) -> Result<(i64, &'static str), ()> {
    if !comma_or_period(value[0]) {
        return Err(());
    }
    let mut v = value;
    if nbytes > 10 {
        v = &v[..10];
        nbytes = 10;
    }
    let mut ns = atoi(&v[1..nbytes]).ok_or(())?;
    if ns < 0 {
        return Ok((ns, "fractional second"));
    }
    for _ in 0..10 - nbytes {
        ns *= 10;
    }
    Ok((ns, ""))
}

fn lookup<'a>(tab: &[&str], val: &'a [u8]) -> Option<(i64, &'a [u8])> {
    for (i, v) in tab.iter().enumerate() {
        let v = v.as_bytes();
        if val.len() >= v.len() && match_fold(&val[..v.len()], v) {
            return Some((i64::try_from(i).unwrap_or(0), &val[v.len()..]));
        }
    }
    None
}

fn match_fold(s1: &[u8], s2: &[u8]) -> bool {
    s1.iter().zip(s2).all(|(&c1, &c2)| {
        if c1 == c2 {
            return true;
        }
        let (c1, c2) = (c1 | 0x20, c2 | 0x20);
        c1 == c2 && c1.is_ascii_lowercase()
    })
}

fn parse_time_zone(value: &[u8]) -> Option<usize> {
    if value.len() < 3 {
        return None;
    }
    if value.starts_with(b"ChST") || value.starts_with(b"MeST") {
        return Some(4);
    }
    if value.starts_with(b"GMT") {
        let rest = &value[3..];
        if rest.is_empty() {
            return Some(3);
        }
        return Some(3 + parse_signed_offset(rest));
    }
    if value[0] == b'+' || value[0] == b'-' {
        let n = parse_signed_offset(value);
        return (n > 0).then_some(n);
    }
    let n_upper = value
        .iter()
        .take(6)
        .take_while(|c| c.is_ascii_uppercase())
        .count();
    match n_upper {
        5 if value[4] == b'T' => Some(5),
        4 if value[3] == b'T' || value.starts_with(b"WITA") => Some(4),
        3 => Some(3),
        _ => None,
    }
}

fn parse_signed_offset(value: &[u8]) -> usize {
    let sign = value[0];
    if sign != b'-' && sign != b'+' {
        return 0;
    }
    match leading_int(&value[1..]) {
        Some((x, rem)) if rem.len() != value.len() - 1 && x <= 23 => value.len() - rem.len(),
        _ => 0,
    }
}

/// `time.ParseInLocation(layout, value, UTC)`; the evaluator treats `Local` as UTC too.
#[allow(clippy::too_many_lines)]
pub(crate) fn parse<'a>(layout: &'a [u8], value: &'a [u8]) -> Result<Time<'a>, ParseError<'a>> {
    let (alayout, avalue) = (layout, value);
    let mut layout = layout;
    let mut value = value;
    let mut range_err: &'static str = "";
    let mut am_set = false;
    let mut pm_set = false;
    let (mut year, mut month, mut day, mut yday) = (0i64, -1i64, -1i64, -1i64);
    let (mut hour, mut min, mut sec, mut nsec) = (0i64, 0i64, 0i64, 0i64);
    let mut z_utc = false;
    let mut zone_offset: i64 = -1;
    let mut zone_name: &'a [u8] = &[];
    let err = |layout_elem: &'a [u8], value_elem: &'a [u8], message: String| ParseError {
        layout: alayout,
        value: avalue,
        layout_elem,
        value_elem,
        message,
    };

    loop {
        let (prefix, std, suffix) = next_std_chunk(layout);
        let stdstr = &layout[prefix.len()..layout.len() - suffix.len()];
        value = skip(value, prefix).map_err(|v| err(prefix, v, String::new()))?;
        if std == 0 {
            if !value.is_empty() {
                return Err(err(&[], value, format!(": extra text: {}", quote(value))));
            }
            break;
        }
        layout = suffix;
        let hold = value;
        let mut ok = true;
        match std & STD_MASK {
            STD_YEAR => {
                if value.len() < 2 {
                    ok = false;
                } else {
                    let p = &value[..2];
                    value = &value[2..];
                    match atoi(p) {
                        Some(y) => year = if y >= 69 { y + 1900 } else { y + 2000 },
                        None => ok = false,
                    }
                }
            }
            STD_LONG_YEAR => {
                if value.len() < 4 || !is_digit(value, 0) {
                    ok = false;
                } else {
                    let p = &value[..4];
                    value = &value[4..];
                    match atoi(p) {
                        Some(y) => year = y,
                        None => ok = false,
                    }
                }
            }
            STD_MONTH | STD_LONG_MONTH => {
                let tab: &[&str] = if std == STD_MONTH {
                    &SHORT_MONTH_NAMES
                } else {
                    &LONG_MONTH_NAMES
                };
                match lookup(tab, value) {
                    Some((m, rest)) => {
                        month = m + 1;
                        value = rest;
                    }
                    None => ok = false,
                }
            }
            STD_NUM_MONTH | STD_ZERO_MONTH => match get_num(value, std == STD_ZERO_MONTH) {
                Some((m, rest)) => {
                    month = m;
                    value = rest;
                    if month <= 0 || 12 < month {
                        range_err = "month";
                    }
                }
                None => ok = false,
            },
            STD_WEEK_DAY | STD_LONG_WEEK_DAY => {
                let tab: &[&str] = if std == STD_WEEK_DAY {
                    &SHORT_DAY_NAMES
                } else {
                    &LONG_DAY_NAMES
                };
                match lookup(tab, value) {
                    Some((_, rest)) => value = rest,
                    None => ok = false,
                }
            }
            STD_DAY | STD_UNDER_DAY | STD_ZERO_DAY => {
                if std == STD_UNDER_DAY && value.first() == Some(&b' ') {
                    value = &value[1..];
                }
                match get_num(value, std == STD_ZERO_DAY) {
                    Some((d, rest)) => {
                        day = d;
                        value = rest;
                    }
                    None => ok = false,
                }
            }
            STD_UNDER_YEAR_DAY | STD_ZERO_YEAR_DAY => {
                for _ in 0..2 {
                    if std == STD_UNDER_YEAR_DAY && value.first() == Some(&b' ') {
                        value = &value[1..];
                    }
                }
                match get_num3(value, std == STD_ZERO_YEAR_DAY) {
                    Some((d, rest)) => {
                        yday = d;
                        value = rest;
                    }
                    None => ok = false,
                }
            }
            STD_HOUR => match get_num(value, false) {
                Some((h, rest)) => {
                    hour = h;
                    value = rest;
                    if !(0..24).contains(&hour) {
                        range_err = "hour";
                    }
                }
                None => ok = false,
            },
            STD_HOUR12 | STD_ZERO_HOUR12 => match get_num(value, std == STD_ZERO_HOUR12) {
                Some((h, rest)) => {
                    hour = h;
                    value = rest;
                    if !(0..=12).contains(&hour) {
                        range_err = "hour";
                    }
                }
                None => ok = false,
            },
            STD_MINUTE | STD_ZERO_MINUTE => match get_num(value, std == STD_ZERO_MINUTE) {
                Some((m, rest)) => {
                    min = m;
                    value = rest;
                    if !(0..60).contains(&min) {
                        range_err = "minute";
                    }
                }
                None => ok = false,
            },
            STD_SECOND | STD_ZERO_SECOND => match get_num(value, std == STD_ZERO_SECOND) {
                Some((s, rest)) => {
                    sec = s;
                    value = rest;
                    if !(0..60).contains(&sec) {
                        range_err = "second";
                    } else if value.len() >= 2 && comma_or_period(value[0]) && is_digit(value, 1) {
                        let (_, next, _) = next_std_chunk(layout);
                        let next = next & STD_MASK;
                        if next != STD_FRAC_SECOND0 && next != STD_FRAC_SECOND9 {
                            let mut n = 2;
                            while n < value.len() && is_digit(value, n) {
                                n += 1;
                            }
                            match parse_nanoseconds(value, n) {
                                Ok((ns, re)) => {
                                    nsec = ns;
                                    range_err = re;
                                }
                                Err(()) => ok = false,
                            }
                            value = &value[n..];
                        }
                    }
                }
                None => ok = false,
            },
            STD_PM | STD_PM_LOWER => {
                if value.len() < 2 {
                    ok = false;
                } else {
                    let p = &value[..2];
                    value = &value[2..];
                    let (pm, am): (&[u8], &[u8]) = if std == STD_PM {
                        (b"PM", b"AM")
                    } else {
                        (b"pm", b"am")
                    };
                    if p == pm {
                        pm_set = true;
                    } else if p == am {
                        am_set = true;
                    } else {
                        ok = false;
                    }
                }
            }
            s @ (STD_ISO8601_TZ
            | STD_ISO8601_SHORT_TZ
            | STD_ISO8601_COLON_TZ
            | STD_ISO8601_SECONDS_TZ
            | STD_ISO8601_COLON_SECONDS_TZ
            | STD_NUM_TZ
            | STD_NUM_SHORT_TZ
            | STD_NUM_COLON_TZ
            | STD_NUM_SECONDS_TZ
            | STD_NUM_COLON_SECONDS_TZ) => {
                let iso = matches!(
                    s,
                    STD_ISO8601_TZ
                        | STD_ISO8601_SHORT_TZ
                        | STD_ISO8601_COLON_TZ
                        | STD_ISO8601_SECONDS_TZ
                        | STD_ISO8601_COLON_SECONDS_TZ
                );
                if iso && value.first() == Some(&b'Z') {
                    value = &value[1..];
                    z_utc = true;
                } else {
                    match parse_num_tz(s, value) {
                        None => ok = false,
                        Some((sign, hh, mm, ss, rest)) => {
                            value = rest;
                            // On a digit error Go keeps the fields parsed so far and still
                            // runs the range checks.
                            let (mut hr, mut mn, mut sc) = (0, 0, 0);
                            match get_num(hh, true) {
                                None => ok = false,
                                Some((h, _)) => {
                                    hr = h;
                                    match get_num(mm, true) {
                                        None => ok = false,
                                        Some((m, _)) => {
                                            mn = m;
                                            match get_num(ss, true) {
                                                None => ok = false,
                                                Some((s, _)) => sc = s,
                                            }
                                        }
                                    }
                                }
                            }
                            if hr > 24 {
                                range_err = "time zone offset hour";
                            }
                            if mn > 60 {
                                range_err = "time zone offset minute";
                            }
                            if sc > 60 {
                                range_err = "time zone offset second";
                            }
                            zone_offset = (hr * 60 + mn) * 60 + sc;
                            match sign {
                                b'+' => {}
                                b'-' => zone_offset = -zone_offset,
                                _ => ok = false,
                            }
                        }
                    }
                }
            }
            STD_TZ => {
                if value.starts_with(b"UTC") {
                    z_utc = true;
                    value = &value[3..];
                } else if let Some(n) = parse_time_zone(value) {
                    zone_name = &value[..n];
                    value = &value[n..];
                } else {
                    ok = false;
                }
            }
            STD_FRAC_SECOND0 => {
                let ndigit = 1 + digits_len(std);
                if value.len() < ndigit {
                    ok = false;
                } else {
                    match parse_nanoseconds(value, ndigit) {
                        Ok((ns, re)) => {
                            nsec = ns;
                            range_err = re;
                        }
                        Err(()) => ok = false,
                    }
                    value = &value[ndigit..];
                }
            }
            STD_FRAC_SECOND9
                if value.len() >= 2 && comma_or_period(value[0]) && value[1].is_ascii_digit() =>
            {
                let mut i = 0;
                while i + 1 < value.len() && value[i + 1].is_ascii_digit() {
                    i += 1;
                }
                match parse_nanoseconds(value, 1 + i) {
                    Ok((ns, re)) => {
                        nsec = ns;
                        range_err = re;
                    }
                    Err(()) => ok = false,
                }
                value = &value[1 + i..];
            }
            _ => {}
        }
        if !range_err.is_empty() {
            return Err(err(stdstr, value, format!(": {range_err} out of range")));
        }
        if !ok {
            return Err(err(stdstr, hold, String::new()));
        }
    }
    if pm_set && hour < 12 {
        hour += 12;
    } else if am_set && hour == 12 {
        hour = 0;
    }

    if yday >= 0 {
        let mut d = 0;
        let mut m = 0;
        if date::is_leap(year) {
            if yday == 31 + 29 {
                m = 2;
                d = 29;
            } else if yday > 31 + 29 {
                yday -= 1;
            }
        }
        if !(1..=365).contains(&yday) {
            return Err(err(&[], value, ": day-of-year out of range".into()));
        }
        if m == 0 {
            m = (yday - 1) / 31 + 1;
            if date::days_before(m + 1) < yday {
                m += 1;
            }
            d = yday - date::days_before(m);
        }
        if month >= 0 && month != m {
            return Err(err(&[], value, ": day-of-year does not match month".into()));
        }
        month = m;
        if day >= 0 && day != d {
            return Err(err(&[], value, ": day-of-year does not match day".into()));
        }
        day = d;
    } else {
        if month < 0 {
            month = 1;
        }
        if day < 0 {
            day = 1;
        }
    }

    if day < 1 || day > date::days_in(month, year) {
        return Err(err(&[], value, ": day out of range".into()));
    }

    let mut t = date::date_utc(year, month, day, hour, min, sec, nsec);
    if z_utc {
        return Ok(t);
    }
    let zone_name = std::str::from_utf8(zone_name).unwrap_or("");
    if zone_offset != -1 {
        t.add_sec(-zone_offset);
        // `Local` (UTC here) has offset 0 and name "UTC".
        if zone_offset == 0 && (zone_name.is_empty() || zone_name == "UTC") {
            return Ok(t);
        }
        t.zone_name = zone_name;
        t.offset = zone_offset;
        return Ok(t);
    }
    if !zone_name.is_empty() {
        let mut offset = 0;
        if zone_name.len() > 3 && zone_name.starts_with("GMT") {
            offset = atoi(&zone_name.as_bytes()[3..]).unwrap_or(0) * 3600;
        }
        t.zone_name = zone_name;
        t.offset = offset;
    }
    Ok(t)
}

type NumTz<'a> = (u8, &'a [u8], &'a [u8], &'a [u8], &'a [u8]);

fn parse_num_tz(std: u32, value: &[u8]) -> Option<NumTz<'_>> {
    const ZERO: &[u8] = b"00";
    match std {
        STD_ISO8601_COLON_TZ | STD_NUM_COLON_TZ => {
            if value.len() < 6 || value[3] != b':' {
                return None;
            }
            Some((value[0], &value[1..3], &value[4..6], ZERO, &value[6..]))
        }
        STD_NUM_SHORT_TZ | STD_ISO8601_SHORT_TZ => {
            if value.len() < 3 {
                return None;
            }
            Some((value[0], &value[1..3], ZERO, ZERO, &value[3..]))
        }
        STD_ISO8601_COLON_SECONDS_TZ | STD_NUM_COLON_SECONDS_TZ => {
            if value.len() < 9 || value[3] != b':' || value[6] != b':' {
                return None;
            }
            Some((
                value[0],
                &value[1..3],
                &value[4..6],
                &value[7..9],
                &value[9..],
            ))
        }
        STD_ISO8601_SECONDS_TZ | STD_NUM_SECONDS_TZ => {
            if value.len() < 7 {
                return None;
            }
            Some((
                value[0],
                &value[1..3],
                &value[3..5],
                &value[5..7],
                &value[7..],
            ))
        }
        _ => {
            if value.len() < 5 {
                return None;
            }
            Some((value[0], &value[1..3], &value[3..5], ZERO, &value[5..]))
        }
    }
}
