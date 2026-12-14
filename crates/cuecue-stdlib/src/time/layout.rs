//! Go's layout engine: `Time.Format` and `time.Parse` (Go 1.27 `time/format.go`).
//!
//! Layouts and values are handled as bytes, exactly like Go, so error messages that slice through a
//! multi-byte character quote the same bytes.

use super::date::{self, Time};

mod parse;

pub(crate) use parse::{leading_int, parse, quote};

// Layout element codes. The values match Go's so the bit tests carry over unchanged.
const STD_NEED_DATE: u32 = 1 << 8;
const STD_NEED_YDAY: u32 = 1 << 9;
const STD_NEED_CLOCK: u32 = 1 << 10;
const STD_ARG_SHIFT: u32 = 16;
const STD_SEPARATOR_SHIFT: u32 = 28;
const STD_MASK: u32 = (1 << STD_ARG_SHIFT) - 1;

const STD_LONG_MONTH: u32 = 1 + STD_NEED_DATE;
const STD_MONTH: u32 = 2 + STD_NEED_DATE;
const STD_NUM_MONTH: u32 = 3 + STD_NEED_DATE;
const STD_ZERO_MONTH: u32 = 4 + STD_NEED_DATE;
const STD_LONG_WEEK_DAY: u32 = 5 + STD_NEED_DATE;
const STD_WEEK_DAY: u32 = 6 + STD_NEED_DATE;
const STD_DAY: u32 = 7 + STD_NEED_DATE;
const STD_UNDER_DAY: u32 = 8 + STD_NEED_DATE;
const STD_ZERO_DAY: u32 = 9 + STD_NEED_DATE;
const STD_UNDER_YEAR_DAY: u32 = 10 + STD_NEED_YDAY;
const STD_ZERO_YEAR_DAY: u32 = 11 + STD_NEED_YDAY;
const STD_HOUR: u32 = 12 + STD_NEED_CLOCK;
const STD_HOUR12: u32 = 13 + STD_NEED_CLOCK;
const STD_ZERO_HOUR12: u32 = 14 + STD_NEED_CLOCK;
const STD_MINUTE: u32 = 15 + STD_NEED_CLOCK;
const STD_ZERO_MINUTE: u32 = 16 + STD_NEED_CLOCK;
const STD_SECOND: u32 = 17 + STD_NEED_CLOCK;
const STD_ZERO_SECOND: u32 = 18 + STD_NEED_CLOCK;
const STD_LONG_YEAR: u32 = 19 + STD_NEED_DATE;
const STD_YEAR: u32 = 20 + STD_NEED_DATE;
const STD_PM: u32 = 21 + STD_NEED_CLOCK;
const STD_PM_LOWER: u32 = 22 + STD_NEED_CLOCK;
const STD_TZ: u32 = 23;
const STD_ISO8601_TZ: u32 = 24;
const STD_ISO8601_SECONDS_TZ: u32 = 25;
const STD_ISO8601_SHORT_TZ: u32 = 26;
const STD_ISO8601_COLON_TZ: u32 = 27;
const STD_ISO8601_COLON_SECONDS_TZ: u32 = 28;
const STD_NUM_TZ: u32 = 29;
const STD_NUM_SECONDS_TZ: u32 = 30;
const STD_NUM_SHORT_TZ: u32 = 31;
const STD_NUM_COLON_TZ: u32 = 32;
const STD_NUM_COLON_SECONDS_TZ: u32 = 33;
const STD_FRAC_SECOND0: u32 = 34;
const STD_FRAC_SECOND9: u32 = 35;

const STD0X: [u32; 6] = [
    STD_ZERO_MONTH,
    STD_ZERO_DAY,
    STD_ZERO_HOUR12,
    STD_ZERO_MINUTE,
    STD_ZERO_SECOND,
    STD_YEAR,
];

const LONG_DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const SHORT_DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const SHORT_MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const LONG_MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn starts_with_lower_case(s: &[u8]) -> bool {
    s.first().is_some_and(u8::is_ascii_lowercase)
}

fn is_digit(s: &[u8], i: usize) -> bool {
    s.get(i).is_some_and(u8::is_ascii_digit)
}

fn std_frac_second(code: u32, n: usize, c: u8) -> u32 {
    // `n & 0xfff` keeps the value in range, as in Go.
    let n = u32::try_from(n & 0xfff).unwrap_or(0);
    let sep = if c == b'.' {
        0
    } else {
        1 << STD_SEPARATOR_SHIFT
    };
    code | (n << STD_ARG_SHIFT) | sep
}

fn digits_len(std: u32) -> usize {
    ((std >> STD_ARG_SHIFT) & 0xfff) as usize
}

fn separator(std: u32) -> u8 {
    if std >> STD_SEPARATOR_SHIFT == 0 {
        b'.'
    } else {
        b','
    }
}

/// Finds the first layout element: returns (prefix, std code, suffix). `std == 0` means none.
#[allow(clippy::too_many_lines)]
fn next_std_chunk(layout: &[u8]) -> (&[u8], u32, &[u8]) {
    let n = layout.len();
    let has = |i: usize, s: &str| layout[i..].starts_with(s.as_bytes());
    for i in 0..n {
        let c = layout[i];
        let r = |std: u32, len: usize| (&layout[..i], std, &layout[i + len..]);
        match c {
            b'J' if has(i, "Jan") => {
                if has(i, "January") {
                    return r(STD_LONG_MONTH, 7);
                }
                if !starts_with_lower_case(&layout[i + 3..]) {
                    return r(STD_MONTH, 3);
                }
            }
            b'M' if n >= i + 3 => {
                if has(i, "Mon") {
                    if has(i, "Monday") {
                        return r(STD_LONG_WEEK_DAY, 6);
                    }
                    if !starts_with_lower_case(&layout[i + 3..]) {
                        return r(STD_WEEK_DAY, 3);
                    }
                }
                if has(i, "MST") {
                    return r(STD_TZ, 3);
                }
            }
            b'0' => {
                if n >= i + 2 && (b'1'..=b'6').contains(&layout[i + 1]) {
                    return r(STD0X[usize::from(layout[i + 1] - b'1')], 2);
                }
                if n >= i + 3 && layout[i + 1] == b'0' && layout[i + 2] == b'2' {
                    return r(STD_ZERO_YEAR_DAY, 3);
                }
            }
            b'1' => {
                if n >= i + 2 && layout[i + 1] == b'5' {
                    return r(STD_HOUR, 2);
                }
                return r(STD_NUM_MONTH, 1);
            }
            b'2' => {
                if has(i, "2006") {
                    return r(STD_LONG_YEAR, 4);
                }
                return r(STD_DAY, 1);
            }
            b'_' => {
                if n >= i + 2 && layout[i + 1] == b'2' {
                    if n >= i + 5 && &layout[i + 1..i + 5] == b"2006" {
                        return (&layout[..=i], STD_LONG_YEAR, &layout[i + 5..]);
                    }
                    return r(STD_UNDER_DAY, 2);
                }
                if n >= i + 3 && layout[i + 1] == b'_' && layout[i + 2] == b'2' {
                    return r(STD_UNDER_YEAR_DAY, 3);
                }
            }
            b'3' => return r(STD_HOUR12, 1),
            b'4' => return r(STD_MINUTE, 1),
            b'5' => return r(STD_SECOND, 1),
            b'P' if n >= i + 2 && layout[i + 1] == b'M' => return r(STD_PM, 2),
            b'p' if n >= i + 2 && layout[i + 1] == b'm' => return r(STD_PM_LOWER, 2),
            b'-' => {
                for (s, std) in [
                    ("-070000", STD_NUM_SECONDS_TZ),
                    ("-07:00:00", STD_NUM_COLON_SECONDS_TZ),
                    ("-0700", STD_NUM_TZ),
                    ("-07:00", STD_NUM_COLON_TZ),
                    ("-07", STD_NUM_SHORT_TZ),
                ] {
                    if has(i, s) {
                        return r(std, s.len());
                    }
                }
            }
            b'Z' => {
                for (s, std) in [
                    ("Z070000", STD_ISO8601_SECONDS_TZ),
                    ("Z07:00:00", STD_ISO8601_COLON_SECONDS_TZ),
                    ("Z0700", STD_ISO8601_TZ),
                    ("Z07:00", STD_ISO8601_COLON_TZ),
                    ("Z07", STD_ISO8601_SHORT_TZ),
                ] {
                    if has(i, s) {
                        return r(std, s.len());
                    }
                }
            }
            b'.' | b',' if i + 1 < n && (layout[i + 1] == b'0' || layout[i + 1] == b'9') => {
                let ch = layout[i + 1];
                let mut j = i + 1;
                while j < n && layout[j] == ch {
                    j += 1;
                }
                if !is_digit(layout, j) {
                    let code = if ch == b'9' {
                        STD_FRAC_SECOND9
                    } else {
                        STD_FRAC_SECOND0
                    };
                    let std = std_frac_second(code, j - (i + 1), c);
                    return (&layout[..i], std, &layout[j..]);
                }
            }
            _ => {}
        }
    }
    (layout, 0, &[])
}

/// Go's `appendInt`: decimal with zero padding to `width` digits.
#[allow(clippy::many_single_char_names)]
pub(crate) fn append_int(b: &mut Vec<u8>, x: i64, width: usize) {
    let mut u = x.unsigned_abs();
    if x < 0 {
        b.push(b'-');
    }
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    loop {
        i -= 1;
        // A single decimal digit.
        tmp[i] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    let n = tmp.len() - i;
    b.extend(std::iter::repeat_n(b'0', width.saturating_sub(n)));
    b.extend_from_slice(&tmp[i..]);
}

fn append_nano(b: &mut Vec<u8>, nanosec: u32, std: u32) {
    let trim = std & STD_MASK == STD_FRAC_SECOND9;
    let n = digits_len(std);
    if trim && (n == 0 || nanosec == 0) {
        return;
    }
    let dot = separator(std);
    b.push(dot);
    let start = b.len();
    append_int(b, i64::from(nanosec), 9);
    if n < 9 {
        b.truncate(start + n);
    }
    if trim {
        while b.last() == Some(&b'0') {
            b.pop();
        }
        if b.last() == Some(&dot) {
            b.pop();
        }
    }
}

/// `t.Format(layout)`.
pub(crate) fn format(t: &Time<'_>, layout: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(layout.len() + 10);
    append_format(&mut b, t, layout);
    b
}

#[allow(clippy::too_many_lines)]
fn append_format(b: &mut Vec<u8>, t: &Time<'_>, mut layout: &[u8]) {
    let abs = t.abs();
    let offset = t.offset;
    let mut civil: Option<date::Civil> = None;
    let mut clock: Option<(i64, i64, i64)> = None;
    while !layout.is_empty() {
        let (prefix, std, suffix) = next_std_chunk(layout);
        b.extend_from_slice(prefix);
        if std == 0 {
            break;
        }
        layout = suffix;
        let c = *civil.get_or_insert_with(|| date::civil(abs));
        let (hour, min, sec) = *clock.get_or_insert_with(|| date::clock(abs));
        match std & STD_MASK {
            STD_YEAR => append_int(b, c.year.wrapping_abs() % 100, 2),
            STD_LONG_YEAR => append_int(b, c.year, 4),
            STD_MONTH => b.extend_from_slice(&month_name(c.month).as_bytes()[..3]),
            STD_LONG_MONTH => b.extend_from_slice(month_name(c.month).as_bytes()),
            STD_NUM_MONTH => append_int(b, c.month, 0),
            STD_ZERO_MONTH => append_int(b, c.month, 2),
            STD_WEEK_DAY => b.extend_from_slice(SHORT_DAY_NAMES[date::weekday(abs)].as_bytes()),
            STD_LONG_WEEK_DAY => b.extend_from_slice(LONG_DAY_NAMES[date::weekday(abs)].as_bytes()),
            STD_DAY => append_int(b, c.day, 0),
            STD_UNDER_DAY => {
                if c.day < 10 {
                    b.push(b' ');
                }
                append_int(b, c.day, 0);
            }
            STD_ZERO_DAY => append_int(b, c.day, 2),
            STD_UNDER_YEAR_DAY => {
                if c.yday < 100 {
                    b.push(b' ');
                    if c.yday < 10 {
                        b.push(b' ');
                    }
                }
                append_int(b, c.yday, 0);
            }
            STD_ZERO_YEAR_DAY => append_int(b, c.yday, 3),
            STD_HOUR => append_int(b, hour, 2),
            STD_HOUR12 | STD_ZERO_HOUR12 => {
                let hr = match hour % 12 {
                    0 => 12,
                    h => h,
                };
                append_int(b, hr, if std == STD_HOUR12 { 0 } else { 2 });
            }
            STD_MINUTE => append_int(b, min, 0),
            STD_ZERO_MINUTE => append_int(b, min, 2),
            STD_SECOND => append_int(b, sec, 0),
            STD_ZERO_SECOND => append_int(b, sec, 2),
            STD_PM => b.extend_from_slice(if hour >= 12 { b"PM" } else { b"AM" }),
            STD_PM_LOWER => b.extend_from_slice(if hour >= 12 { b"pm" } else { b"am" }),
            STD_ISO8601_TZ
            | STD_ISO8601_COLON_TZ
            | STD_ISO8601_SECONDS_TZ
            | STD_ISO8601_SHORT_TZ
            | STD_ISO8601_COLON_SECONDS_TZ
            | STD_NUM_TZ
            | STD_NUM_COLON_TZ
            | STD_NUM_SECONDS_TZ
            | STD_NUM_SHORT_TZ
            | STD_NUM_COLON_SECONDS_TZ => {
                let iso = matches!(
                    std,
                    STD_ISO8601_TZ
                        | STD_ISO8601_COLON_TZ
                        | STD_ISO8601_SECONDS_TZ
                        | STD_ISO8601_SHORT_TZ
                        | STD_ISO8601_COLON_SECONDS_TZ
                );
                if offset == 0 && iso {
                    b.push(b'Z');
                    continue;
                }
                let mut zone = offset / 60;
                let mut absoffset = offset;
                if zone < 0 {
                    b.push(b'-');
                    zone = -zone;
                    absoffset = -absoffset;
                } else {
                    b.push(b'+');
                }
                append_int(b, zone / 60, 2);
                if matches!(
                    std,
                    STD_ISO8601_COLON_TZ
                        | STD_NUM_COLON_TZ
                        | STD_ISO8601_COLON_SECONDS_TZ
                        | STD_NUM_COLON_SECONDS_TZ
                ) {
                    b.push(b':');
                }
                if std != STD_NUM_SHORT_TZ && std != STD_ISO8601_SHORT_TZ {
                    append_int(b, zone % 60, 2);
                }
                if matches!(
                    std,
                    STD_ISO8601_SECONDS_TZ
                        | STD_NUM_SECONDS_TZ
                        | STD_NUM_COLON_SECONDS_TZ
                        | STD_ISO8601_COLON_SECONDS_TZ
                ) {
                    if std == STD_NUM_COLON_SECONDS_TZ || std == STD_ISO8601_COLON_SECONDS_TZ {
                        b.push(b':');
                    }
                    append_int(b, absoffset % 60, 2);
                }
            }
            STD_TZ => {
                if !t.zone_name.is_empty() {
                    b.extend_from_slice(t.zone_name.as_bytes());
                    continue;
                }
                let mut zone = offset / 60;
                if zone < 0 {
                    b.push(b'-');
                    zone = -zone;
                } else {
                    b.push(b'+');
                }
                append_int(b, zone / 60, 2);
                append_int(b, zone % 60, 2);
            }
            STD_FRAC_SECOND0 | STD_FRAC_SECOND9 => append_nano(b, t.nsec, std),
            _ => {}
        }
    }
}

fn month_name(m: i64) -> &'static str {
    usize::try_from(m - 1)
        .ok()
        .and_then(|i| LONG_MONTH_NAMES.get(i))
        .copied()
        .unwrap_or("%!Month")
}
