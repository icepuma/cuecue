//! CUE package `time`: Go layouts, RFC 3339 instants and durations.
//!
//! CUE parses in UTC. For display, Go's time.FormatString recognizes numeric
//! RFC 3339 offsets that match the local time zone at that instant.
//!
//! Errors are Go's error messages; the evaluator adds the `error in call to time.X:` prefix.

mod date;
mod duration;
mod layout;
pub mod local;

pub use duration::format_duration;

use date::Time;

use crate::StdError;

pub const NANOSECOND: i64 = 1;
pub const MICROSECOND: i64 = 1000;
pub const MILLISECOND: i64 = 1_000_000;
pub const SECOND: i64 = 1_000_000_000;
pub const MINUTE: i64 = 60_000_000_000;
pub const HOUR: i64 = 3_600_000_000_000;

pub const ANSIC: &str = "Mon Jan _2 15:04:05 2006";
pub const UNIX_DATE: &str = "Mon Jan _2 15:04:05 MST 2006";
pub const RUBY_DATE: &str = "Mon Jan 02 15:04:05 -0700 2006";
pub const RFC822: &str = "02 Jan 06 15:04 MST";
pub const RFC822Z: &str = "02 Jan 06 15:04 -0700";
pub const RFC850: &str = "Monday, 02-Jan-06 15:04:05 MST";
pub const RFC1123: &str = "Mon, 02 Jan 2006 15:04:05 MST";
pub const RFC1123Z: &str = "Mon, 02 Jan 2006 15:04:05 -0700";
pub const RFC3339: &str = "2006-01-02T15:04:05Z07:00";
pub const RFC3339_NANO: &str = "2006-01-02T15:04:05.999999999Z07:00";
pub const RFC3339_DATE: &str = "2006-01-02";
pub const KITCHEN: &str = "3:04PM";
pub const KITCHEN24: &str = "15:04";

/// `January` … `December` = 1 … 12, as CUE exposes them.
pub const MONTHS: [(&str, i64); 12] = [
    ("January", 1),
    ("February", 2),
    ("March", 3),
    ("April", 4),
    ("May", 5),
    ("June", 6),
    ("July", 7),
    ("August", 8),
    ("September", 9),
    ("October", 10),
    ("November", 11),
    ("December", 12),
];

/// `Sunday` … `Saturday` = 0 … 6.
pub const WEEKDAYS: [(&str, i64); 7] = [
    ("Sunday", 0),
    ("Monday", 1),
    ("Tuesday", 2),
    ("Wednesday", 3),
    ("Thursday", 4),
    ("Friday", 5),
    ("Saturday", 6),
];

/// The fields of `time.Split`, in CUE's output order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parts {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub nanosecond: i64,
}

fn rfc3339(t: &Time<'_>) -> String {
    // The layout only emits ASCII.
    String::from_utf8_lossy(&layout::format(t, RFC3339_NANO.as_bytes())).into_owned()
}

fn parse_rfc3339(value: &str) -> Result<Time<'_>, StdError> {
    layout::parse(RFC3339_NANO.as_bytes(), value.as_bytes())
        .map_err(|e| StdError::new(e.to_string()))
}

/// `time.Time`: whether `s` is an RFC 3339 date-time.
pub fn time(s: &str) -> Result<(), StdError> {
    format(s, RFC3339_NANO)
}

/// `time.Format(value, layout)`: whether `value` parses with `layout`.
pub fn format(value: &str, layout: &str) -> Result<(), StdError> {
    match layout::parse(layout.as_bytes(), value.as_bytes()) {
        Ok(_) => Ok(()),
        Err(_) => Err(StdError::new(format!(
            "invalid time {}",
            crate::template::quote(value)
        ))),
    }
}

/// `time.FormatString(layout, value)`.
pub fn format_string(layout: &str, value: &str) -> Result<String, StdError> {
    let mut t = parse_rfc3339(value)?;
    // Go time.Parse preserves an explicit Z. For numeric offsets it uses
    // Local when the offset matches, and an unnamed fixed zone otherwise.
    if !value.ends_with('Z') {
        let (name, offset) = local::lookup(t.unix_sec());
        t.zone_name = if t.offset == i64::from(offset) {
            name
        } else {
            ""
        };
    }
    // Layout text is copied verbatim and the elements are ASCII, so the result is UTF-8.
    Ok(String::from_utf8_lossy(&layout::format(&t, layout.as_bytes())).into_owned())
}

/// `time.Parse(layout, value)`: the instant as an RFC 3339 string in UTC.
pub fn parse(layout: &str, value: &str) -> Result<String, StdError> {
    let t = layout::parse(layout.as_bytes(), value.as_bytes())
        .map_err(|e| StdError::new(e.to_string()))?;
    Ok(rfc3339(&t.utc()))
}

/// `time.Unix(sec, nsec)` as an RFC 3339 string in UTC.
pub fn unix(sec: i64, nsec: i64) -> String {
    rfc3339(&Time::unix(sec, nsec))
}

/// `time.ToUnix(value)`: seconds since the Unix epoch.
pub fn to_unix(value: &str) -> Result<i64, StdError> {
    Ok(parse_rfc3339(value)?.unix_sec())
}

/// `time.ToUnixNano(value)`: nanoseconds since the Unix epoch.
pub fn to_unix_nano(value: &str) -> Result<i128, StdError> {
    let t = parse_rfc3339(value)?;
    Ok(i128::from(t.unix_sec()) * 1_000_000_000 + i128::from(t.nsec))
}

/// `time.Split(t)`.
pub fn split(value: &str) -> Result<Parts, StdError> {
    let t = parse_rfc3339(value)?;
    let abs = t.abs();
    let c = date::civil(abs);
    let (hour, minute, second) = date::clock(abs);
    Ok(Parts {
        year: c.year,
        month: c.month,
        day: c.day,
        hour,
        minute,
        second,
        nanosecond: i64::from(t.nsec),
    })
}

/// A Go `time.Time` without its zone name: what `time.Parse(time.RFC3339, s)` gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instant {
    pub unix_sec: i64,
    pub nsec: u32,
    /// Seconds east of UTC.
    pub offset: i64,
}

/// `time.Parse(time.RFC3339, value)` (which also takes fractional seconds), with Go's error.
pub fn parse_rfc3339_instant(value: &str) -> Result<Instant, StdError> {
    let t = layout::parse(RFC3339.as_bytes(), value.as_bytes())
        .map_err(|e| StdError::new(e.to_string()))?;
    Ok(Instant {
        unix_sec: t.unix_sec(),
        nsec: t.nsec,
        offset: t.offset,
    })
}

/// `t.Format(time.RFC3339Nano)`.
pub fn format_rfc3339_nano(t: Instant) -> String {
    let mut u = Time::unix(t.unix_sec, i64::from(t.nsec));
    u.zone_name = "";
    u.offset = t.offset;
    rfc3339(&u)
}

/// `time.Duration`: whether `s` is a valid duration.
pub fn duration(s: &str) -> Result<(), StdError> {
    parse_duration(s).map(|_| ())
}

/// `time.ParseDuration(s)`: nanoseconds.
pub fn parse_duration(s: &str) -> Result<i64, StdError> {
    duration::parse_duration(s).map_err(StdError::new)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn upstream_gen() {
        assert_eq!(
            unix(1_500_000_000, 123_456),
            "2017-07-14T02:40:00.000123456Z"
        );
        assert_eq!(
            parse(RFC822, "01 Jul 21 17:54 CEST").unwrap(),
            "2021-07-01T17:54:00Z"
        );
        assert_eq!(
            parse(RFC3339_DATE, "2021-02-19").unwrap(),
            "2021-02-19T00:00:00Z"
        );
        let l = "01/02 03:04:05PM '06 -0700";
        assert_eq!(parse(l, l).unwrap(), "2006-01-02T22:04:05Z");
        assert_eq!(
            to_unix("2019-01-02T15:04:05").unwrap_err().message(),
            r#"parsing time "2019-01-02T15:04:05" as "2006-01-02T15:04:05.999999999Z07:00": cannot parse "" as "Z07:00""#
        );
        assert_eq!(
            to_unix("2019-01-02T15:04:61Z").unwrap_err().message(),
            r#"parsing time "2019-01-02T15:04:61Z": second out of range"#
        );
        assert_eq!(
            to_unix_nano("9999-12-31T23:59:59.999999999Z").unwrap(),
            253_402_300_799_999_999_999
        );
        assert_eq!(unix(0, i64::MIN), "1677-09-21T00:12:43.145224192Z");
        assert_eq!(
            time("no time").unwrap_err().message(),
            r#"invalid time "no time""#
        );
        assert!(time("1937-01-01T12:00:27.87+00:20").is_ok());
    }
}
