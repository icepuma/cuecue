//! Go's `time.Local` (go1.27, Unix): the zone from `$TZ` or `/etc/localtime`, read from `TZif`
//! data (`LoadLocationFromTZData`) and looked up like `Location.lookup`, including the POSIX TZ
//! rule a `TZif` footer carries for times past its last transition (`tzset`).

use std::fmt::Write as _;
use std::sync::OnceLock;

// Howard Hinnant's civil calendar algorithms.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// RFC 3339 in the local zone, as Go's `time.Unix(sec, 0).Format(time.RFC3339)` (and
/// `json.Marshal` of such a time): `Z` for a zero offset.
pub fn format_rfc3339(sec: i64) -> String {
    format(local(), sec, None)
}

/// slog's `appendRFC3339Millis` of a time in the local zone.
pub fn format_rfc3339_millis(sec: i64, millis: u32) -> String {
    format(local(), sec, Some(millis))
}

#[allow(clippy::many_single_char_names)] // date fields, as in auth.rs
fn format(loc: &Location, sec: i64, millis: Option<u32>) -> String {
    let off = loc.offset(sec);
    let t = sec + i64::from(off);
    let (days, s) = (t.div_euclid(86400), t.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    let mut out = format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    );
    if let Some(ms) = millis {
        let _ = write!(out, ".{ms:03}");
    }
    if off == 0 {
        out.push('Z');
    } else {
        let (sign, a) = if off < 0 { ('-', -off) } else { ('+', off) };
        let _ = write!(out, "{sign}{:02}:{:02}", a / 3600, a / 60 % 60);
    }
    out
}

/// The local zone's offset east of UTC at Unix time `sec`.
pub fn offset(sec: i64) -> i32 {
    local().offset(sec)
}

pub(super) fn lookup(sec: i64) -> (&'static str, i32) {
    local().lookup(sec)
}

fn local() -> &'static Location {
    static LOCAL: OnceLock<Location> = OnceLock::new();
    LOCAL.get_or_init(|| {
        init_local(
            std::env::var_os("TZ")
                .map(|s| s.to_string_lossy().into_owned())
                .as_deref(),
        )
    })
}

/// Go's `initLocal` (`zoneinfo_unix.go`), given `$TZ`.
fn init_local(tz: Option<&str>) -> Location {
    const SOURCES: [&str; 4] = [
        "/usr/share/zoneinfo/",
        "/usr/share/lib/zoneinfo/",
        "/usr/lib/locale/TZ/",
        "/etc/zoneinfo",
    ];
    let load = |name: &str, sources: &[&str]| {
        sources.iter().find_map(|dir| {
            let path = if dir.is_empty() {
                name.to_owned()
            } else {
                format!("{dir}/{name}")
            };
            std::fs::read(path)
                .ok()
                .and_then(|d| Location::from_tzdata(&d))
        })
    };
    let found = match tz {
        None => load("localtime", &["/etc"]),
        Some(tz) if !tz.is_empty() => {
            let tz = tz.strip_prefix(':').unwrap_or(tz);
            if tz.starts_with('/') {
                load(tz, &[""])
            } else if !tz.is_empty() && tz != "UTC" {
                load(tz, &SOURCES)
            } else {
                None
            }
        }
        Some(_) => None,
    };
    found.unwrap_or_default()
}

/// A zone: its offset east of UTC and whether it is daylight saving time.
#[derive(Clone, Debug, PartialEq)]
struct Zone {
    name: String,
    offset: i32,
    is_dst: bool,
}

/// Go's `Location`, with transition names and offsets. The default is UTC.
#[derive(Debug, Default, PartialEq)]
struct Location {
    zones: Vec<Zone>,
    /// Transitions: (when, zone index).
    tx: Vec<(i64, usize)>,
    extend: String,
}

impl Location {
    /// Go's `LoadLocationFromTZData`; `None` for bad data.
    fn from_tzdata(data: &[u8]) -> Option<Location> {
        let mut d = DataIo(data);
        if d.read(4)? != b"TZif" {
            return None;
        }
        let version = match d.read(16)?[0] {
            0 => 1,
            b'2' => 2,
            b'3' => 3,
            _ => return None,
        };
        // UTCLocal, StdWall, Leap, Time, Zone, Char.
        let mut n = d.counts()?;
        let mut size = 4;
        if version > 1 {
            let skip = n[3] * 4 + n[3] + n[4] * 6 + n[5] + n[2] * 8 + n[1] + n[0] + 4 + 16;
            // Go's `dataIO.read` past the end sets an error that the next reads report.
            d.read(skip)?;
            n = d.counts()?;
            size = 8;
        }
        let txtimes = d.read(n[3] * size)?;
        let txzones = d.read(n[3])?;
        let zonedata = d.read(n[4] * 6)?;
        let names = d.read(n[5])?;
        d.read(n[2] * (size + 4))?;
        d.read(n[1])?;
        d.read(n[0])?;
        let rest = d.0;
        let extend = if rest.len() > 2 && rest[0] == b'\n' && rest[rest.len() - 1] == b'\n' {
            String::from_utf8_lossy(&rest[1..rest.len() - 1]).into_owned()
        } else {
            String::new()
        };
        if n[4] == 0 {
            return None;
        }
        let mut zones = Vec::with_capacity(n[4]);
        for z in zonedata.as_chunks::<6>().0 {
            if usize::from(z[5]) >= names.len() {
                return None;
            }
            let name = names[usize::from(z[5])..].split(|&b| b == 0).next()?;
            zones.push(Zone {
                name: String::from_utf8_lossy(name).into_owned(),
                offset: i32::from_be_bytes([z[0], z[1], z[2], z[3]]),
                is_dst: z[4] != 0,
            });
        }
        let mut tx = Vec::with_capacity(n[3]);
        for (i, &zi) in txzones.iter().enumerate() {
            let t = &txtimes[i * size..(i + 1) * size];
            let when = if size == 4 {
                i64::from(i32::from_be_bytes(t.try_into().ok()?))
            } else {
                i64::from_be_bytes(t.try_into().ok()?)
            };
            if usize::from(zi) >= zones.len() {
                return None;
            }
            tx.push((when, usize::from(zi)));
        }
        if tx.is_empty() {
            tx.push((i64::MIN, 0)); // `alpha`
        }
        Some(Location { zones, tx, extend })
    }

    /// The offset of Go's `Location.lookup(sec)`.
    fn offset(&self, sec: i64) -> i32 {
        self.lookup(sec).1
    }

    fn lookup(&self, sec: i64) -> (&str, i32) {
        if self.zones.is_empty() {
            return ("UTC", 0);
        }
        if self.tx.is_empty() || sec < self.tx[0].0 {
            let z = &self.zones[self.lookup_first_zone()];
            return (&z.name, z.offset);
        }
        let (mut lo, mut hi) = (0, self.tx.len());
        while hi - lo > 1 {
            let m = usize::midpoint(lo, hi);
            if sec < self.tx[m].0 {
                hi = m;
            } else {
                lo = m;
            }
        }
        let zone = &self.zones[self.tx[lo].1];
        if lo == self.tx.len() - 1
            && !self.extend.is_empty()
            && let Some(off) = tzset(&self.extend, sec)
        {
            return off;
        }
        (&zone.name, zone.offset)
    }

    /// Go's `lookupFirstZone`.
    fn lookup_first_zone(&self) -> usize {
        if !self.tx.iter().any(|t| t.1 == 0) {
            return 0;
        }
        if let Some(&(_, first)) = self.tx.first()
            && self.zones[first].is_dst
            && let Some(zi) = (0..first).rev().find(|&zi| !self.zones[zi].is_dst)
        {
            return zi;
        }
        self.zones.iter().position(|z| !z.is_dst).unwrap_or(0)
    }
}

/// Go's `dataIO`: big-endian reads from the front of the data.
struct DataIo<'a>(&'a [u8]);

impl<'a> DataIo<'a> {
    fn read(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    /// The six header counts, each a `big4` that must fit an `int`.
    fn counts(&mut self) -> Option<[usize; 6]> {
        let mut n = [0usize; 6];
        for x in &mut n {
            *x = usize::try_from(u32::from_be_bytes(self.read(4)?.try_into().ok()?)).ok()?;
        }
        Some(n)
    }
}

/// The name and offset Go's `tzset` gives for `sec` under the POSIX TZ string `s`.
fn tzset(s: &str, sec: i64) -> Option<(&str, i32)> {
    let (std_name, s) = tzset_name(s)?;
    let (std_off, mut s) = tzset_offset(s)?;
    let std_off = -std_off;
    if s.is_empty() || s.starts_with(',') {
        return Some((std_name, std_off));
    }
    let (dst_name, rest) = tzset_name(s)?;
    s = rest;
    let dst_off = if s.is_empty() || s.starts_with(',') {
        std_off + 3600
    } else {
        let (o, rest) = tzset_offset(s)?;
        s = rest;
        -o
    };
    if s.is_empty() {
        s = ",M3.2.0,M11.1.0";
    }
    let s = s.strip_prefix([',', ';'])?;
    let (start, s) = tzset_rule(s)?;
    let s = s.strip_prefix(',')?;
    let (end, s) = tzset_rule(s)?;
    if !s.is_empty() {
        return None;
    }
    let days = sec.div_euclid(86400);
    let (year, _, _) = civil_from_days(days);
    let yday = days - days_from_civil(year, 1, 1) + 1;
    let ysec = (yday - 1) * 86400 + sec % 86400;
    let mut start_sec = tzrule_time(year, start, std_off);
    let mut end_sec = tzrule_time(year, end, dst_off);
    let (mut std, mut dst) = ((std_name, std_off), (dst_name, dst_off));
    if end_sec < start_sec {
        std::mem::swap(&mut start_sec, &mut end_sec);
        std::mem::swap(&mut std, &mut dst);
    }
    Some(if ysec < start_sec || ysec >= end_sec {
        std
    } else {
        dst
    })
}

fn tzset_name(s: &str) -> Option<(&str, &str)> {
    if let Some(r) = s.strip_prefix('<') {
        let i = r.find('>')?;
        return Some((&r[..i], &r[i + 1..]));
    }
    match s.find(|c: char| c.is_ascii_digit() || matches!(c, ',' | '-' | '+')) {
        Some(i) if i < 3 => None,
        Some(i) => Some((&s[..i], &s[i..])),
        None if s.len() < 3 => None,
        None => Some((s, "")),
    }
}

fn tzset_offset(s: &str) -> Option<(i32, &str)> {
    let (neg, s) = match s.as_bytes().first()? {
        b'+' => (false, &s[1..]),
        b'-' => (true, &s[1..]),
        _ => (false, s),
    };
    let sign = |o: i32| if neg { -o } else { o };
    let (hours, s) = tzset_num(s, 0, 24 * 7)?;
    let mut off = hours * 3600;
    let Some(s) = s.strip_prefix(':') else {
        return Some((sign(off), s));
    };
    let (mins, s) = tzset_num(s, 0, 59)?;
    off += mins * 60;
    let Some(s) = s.strip_prefix(':') else {
        return Some((sign(off), s));
    };
    let (secs, s) = tzset_num(s, 0, 59)?;
    Some((sign(off + secs), s))
}

#[derive(Clone, Copy)]
enum Rule {
    Julian(i32),
    Doy(i32),
    MonthWeekDay { mon: i32, week: i32, day: i32 },
}

fn tzset_rule(s: &str) -> Option<((Rule, i32), &str)> {
    let (r, s) = if let Some(s) = s.strip_prefix('J') {
        let (d, s) = tzset_num(s, 1, 365)?;
        (Rule::Julian(d), s)
    } else if let Some(s) = s.strip_prefix('M') {
        let (mon, s) = tzset_num(s, 1, 12)?;
        let (week, s) = tzset_num(s.strip_prefix('.')?, 1, 5)?;
        let (day, s) = tzset_num(s.strip_prefix('.')?, 0, 6)?;
        (Rule::MonthWeekDay { mon, week, day }, s)
    } else {
        let (d, s) = tzset_num(s, 0, 365)?;
        (Rule::Doy(d), s)
    };
    match s.strip_prefix('/') {
        None => Some(((r, 2 * 3600), s)),
        Some(s) => {
            let (t, s) = tzset_offset(s)?;
            Some(((r, t), s))
        }
    }
}

fn tzset_num(s: &str, min: i32, max: i32) -> Option<(i32, &str)> {
    if s.is_empty() {
        return None;
    }
    let mut num = 0;
    for (i, c) in s.char_indices() {
        let Some(d) = c.to_digit(10) else {
            if i == 0 || num < min {
                return None;
            }
            return Some((num, &s[i..]));
        };
        num = num * 10 + i32::try_from(d).ok()?;
        if num > max {
            return None;
        }
    }
    (num >= min).then_some((num, ""))
}

fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// Go's `tzruleTime`: seconds into `year` at which rule `r` (at local time `r.1`) applies.
fn tzrule_time(year: i64, (r, time): (Rule, i32), off: i32) -> i64 {
    const DAYS_BEFORE: [i64; 13] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365];
    let s = match r {
        Rule::Julian(day) => {
            let mut s = (i64::from(day) - 1) * 86400;
            if is_leap(year) && day >= 60 {
                s += 86400;
            }
            s
        }
        Rule::Doy(day) => i64::from(day) * 86400,
        Rule::MonthWeekDay { mon, week, day } => {
            let (mon, week, day) = (i64::from(mon), i64::from(week), i64::from(day));
            let m1 = (mon + 9) % 12 + 1;
            let yy0 = if mon <= 2 { year - 1 } else { year };
            let (yy1, yy2) = (yy0 / 100, yy0 % 100);
            let mut dow = ((26 * m1 - 2) / 10 + 1 + yy2 + yy2 / 4 + yy1 / 4 - 2 * yy1) % 7;
            if dow < 0 {
                dow += 7;
            }
            let mut d = day - dow;
            if d < 0 {
                d += 7;
            }
            let days_in = |m: i64| {
                let n = DAYS_BEFORE[usize::try_from(m).unwrap_or(0)]
                    - DAYS_BEFORE[usize::try_from(m - 1).unwrap_or(0)];
                if m == 2 && is_leap(year) { n + 1 } else { n }
            };
            for _ in 1..week {
                if d + 7 >= days_in(mon) {
                    break;
                }
                d += 7;
            }
            d += DAYS_BEFORE[usize::try_from(mon - 1).unwrap_or(0)];
            if is_leap(year) && mon > 2 {
                d += 1;
            }
            d * 86400
        }
    };
    s + i64::from(time) - i64::from(off)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::many_single_char_names)]
    fn with_tz(tz: Option<&str>, sec: i64) -> String {
        let loc = init_local(tz);
        let off = loc.offset(sec);
        let t = sec + i64::from(off);
        let (y, m, d) = civil_from_days(t.div_euclid(86400));
        let s = t.rem_euclid(86400);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02} {off}",
            s / 3600,
            s / 60 % 60
        )
    }

    /// Outputs of Go's `time.Unix(sec, 0).Local()` under these `TZ` values (go1.27.4).
    #[test]
    fn matches_go_time_local() {
        // 2024-07-01 12:00 UTC (summer), 2024-01-15 12:00 UTC, 2100-06-30 20:00 UTC and
        // 2100-01-01 00:00 UTC (past the table: from the footer rule).
        let cases = [
            (
                Some("Europe/Berlin"),
                1_719_835_200,
                "2024-07-01T14:00 7200",
            ),
            (
                Some("Europe/Berlin"),
                1_705_320_000,
                "2024-01-15T13:00 3600",
            ),
            (
                Some(":Europe/Berlin"),
                4_118_068_800,
                "2100-06-30T22:00 7200",
            ),
            (
                Some("America/New_York"),
                4_118_068_800,
                "2100-06-30T16:00 -14400",
            ),
            (
                Some("Australia/Sydney"),
                1_719_835_200,
                "2024-07-01T22:00 36000",
            ),
            (
                Some("Australia/Sydney"),
                4_102_444_800,
                "2100-01-01T11:00 39600",
            ),
            (Some(""), 1_719_835_200, "2024-07-01T12:00 0"),
            (Some("UTC"), 1_719_835_200, "2024-07-01T12:00 0"),
            (Some("No/Such_Zone"), 1_719_835_200, "2024-07-01T12:00 0"),
            (
                Some("/usr/share/zoneinfo/Asia/Kolkata"),
                1_719_835_200,
                "2024-07-01T17:30 19800",
            ),
        ];
        for (tz, sec, want) in cases {
            assert_eq!(with_tz(tz, sec), want, "TZ={tz:?} sec={sec}");
        }
        // `Format(time.RFC3339)` and slog's milliseconds: `Z` only for a zero offset.
        let berlin = init_local(Some("Europe/Berlin"));
        assert_eq!(berlin.lookup(1_705_320_000), ("CET", 3600));
        assert_eq!(berlin.lookup(4_118_068_800), ("CEST", 7200));
        assert_eq!(
            format(&berlin, 1_705_320_000, None),
            "2024-01-15T13:00:00+01:00"
        );
        let kolkata = init_local(Some("Asia/Kolkata"));
        assert_eq!(
            format(&kolkata, 1_719_835_200, Some(7)),
            "2024-07-01T17:30:00.007+05:30"
        );
        let utc = init_local(Some(""));
        assert_eq!(
            format(&utc, 1_719_835_200, Some(70)),
            "2024-07-01T12:00:00.070Z"
        );
    }
}
