//! Go's `time.Time` representation and calendar arithmetic (Go 1.27 `time/time.go`).
//!
//! Every operation mirrors Go's integer arithmetic, including two's-complement wrapping, so that
//! out-of-range instants (e.g. `time.Unix(1<<62, 0)`) format exactly like the oracle.

pub(crate) const SECONDS_PER_MINUTE: i64 = 60;
pub(crate) const SECONDS_PER_HOUR: i64 = 60 * SECONDS_PER_MINUTE;
pub(crate) const SECONDS_PER_DAY: i64 = 24 * SECONDS_PER_HOUR;

const MARCH_THRU_DECEMBER: u64 = 31 + 30 + 31 + 30 + 31 + 31 + 30 + 31 + 30 + 31;
const ABSOLUTE_YEARS: u64 = 292_277_022_400;
/// `-(absoluteYears*365.2425 + marchThruDecember) * secondsPerDay`.
const ABSOLUTE_TO_INTERNAL: i64 = -9_223_371_966_606_163_200;
const INTERNAL_TO_ABSOLUTE: i64 = -ABSOLUTE_TO_INTERNAL;
pub(crate) const UNIX_TO_INTERNAL: i64 =
    (1969 * 365 + 1969 / 4 - 1969 / 100 + 1969 / 400) * SECONDS_PER_DAY;
pub(crate) const INTERNAL_TO_UNIX: i64 = -UNIX_TO_INTERNAL;
const ABSOLUTE_TO_UNIX: i64 = ABSOLUTE_TO_INTERNAL + INTERNAL_TO_UNIX;

/// A Go `time.Time` without monotonic reading, plus its location reduced to a fixed zone.
///
/// The evaluator is hermetic: `Local` is treated as UTC, so every location is either UTC
/// (`name == "UTC"`, `offset == 0`) or a `FixedZone(name, offset)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Time<'a> {
    /// Seconds since January 1, year 1 00:00:00 UTC.
    pub(crate) sec: i64,
    /// Nanoseconds within the second, in `[0, 999_999_999]`.
    pub(crate) nsec: u32,
    pub(crate) zone_name: &'a str,
    pub(crate) offset: i64,
}

impl Time<'_> {
    /// `time.Unix(sec, nsec)` in UTC.
    pub(crate) fn unix(mut sec: i64, mut nsec: i64) -> Time<'static> {
        if !(0..1_000_000_000).contains(&nsec) {
            let n = nsec / 1_000_000_000;
            sec = sec.wrapping_add(n);
            nsec -= n * 1_000_000_000;
            if nsec < 0 {
                nsec += 1_000_000_000;
                sec = sec.wrapping_sub(1);
            }
        }
        Time {
            sec: sec.wrapping_add(UNIX_TO_INTERNAL),
            // In range after normalisation.
            nsec: u32::try_from(nsec).unwrap_or(0),
            zone_name: "UTC",
            offset: 0,
        }
    }

    pub(crate) fn unix_sec(&self) -> i64 {
        self.sec.wrapping_add(INTERNAL_TO_UNIX)
    }

    /// `t.addSec(d)`, saturating like Go.
    pub(crate) fn add_sec(&mut self, d: i64) {
        self.sec = match self.sec.checked_add(d) {
            Some(s) => s,
            None if d > 0 => i64::MAX,
            None => -i64::MAX,
        };
    }

    pub(crate) fn utc(self) -> Time<'static> {
        Time {
            sec: self.sec,
            nsec: self.nsec,
            zone_name: "UTC",
            offset: 0,
        }
    }

    /// Seconds since the absolute epoch, shifted into the time's zone.
    pub(crate) fn abs(&self) -> u64 {
        self.unix_sec()
            .wrapping_add(self.offset)
            .wrapping_add(UNIX_TO_INTERNAL + INTERNAL_TO_ABSOLUTE)
            .cast_unsigned()
    }
}

/// `time.Date(year, month, day, hour, min, sec, nsec, UTC)`.
pub(crate) fn date_utc(
    mut year: i64,
    month: i64,
    mut day: i64,
    mut hour: i64,
    mut min: i64,
    mut sec: i64,
    mut nsec: i64,
) -> Time<'static> {
    let mut m = month - 1;
    (year, m) = norm(year, m, 12);
    let month = m + 1;
    (sec, nsec) = norm(sec, nsec, 1_000_000_000);
    (min, sec) = norm(min, sec, 60);
    (hour, min) = norm(hour, min, 60);
    (day, hour) = norm(day, hour, 24);
    let unix = date_to_abs_days(year, month, day)
        .cast_signed()
        .wrapping_mul(SECONDS_PER_DAY)
        .wrapping_add(hour * SECONDS_PER_HOUR + min * SECONDS_PER_MINUTE + sec)
        .wrapping_add(ABSOLUTE_TO_UNIX);
    Time::unix(unix, nsec)
}

fn norm(mut hi: i64, mut lo: i64, base: i64) -> (i64, i64) {
    if lo < 0 {
        let n = (-lo - 1) / base + 1;
        hi -= n;
        lo += n * base;
    }
    if lo >= base {
        let n = lo / base;
        hi += n;
        lo -= n * base;
    }
    (hi, lo)
}

#[allow(clippy::cast_possible_truncation)]
fn date_to_abs_days(year: i64, month: i64, day: i64) -> u64 {
    let mut amonth = month.cast_unsigned() as u32;
    let jan_feb = u32::from(amonth < 3);
    amonth = amonth.wrapping_add(12 * jan_feb);
    let y = year
        .cast_unsigned()
        .wrapping_sub(u64::from(jan_feb))
        .wrapping_add(ABSOLUTE_YEARS);
    let ayday = (979u32.wrapping_mul(amonth).wrapping_sub(2919)) >> 5;
    let century = y / 100;
    let cyear = (y % 100) as u32;
    let cday = 1461 * cyear / 4;
    let centurydays = 146_097u64.wrapping_mul(century) / 4;
    centurydays.wrapping_add(
        i64::from(cday.wrapping_add(ayday))
            .wrapping_add(day)
            .wrapping_sub(1)
            .cast_unsigned(),
    )
}

/// The calendar fields of an absolute day number.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Civil {
    pub(crate) year: i64,
    pub(crate) month: i64,
    pub(crate) day: i64,
    pub(crate) yday: i64,
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn civil(abs: u64) -> Civil {
    let days = abs / SECONDS_PER_DAY.cast_unsigned();
    // days.split()
    let d = days.wrapping_mul(4).wrapping_add(3);
    let century = d / 146_097;
    let cd = (d % 146_097) as u32 | 3;
    let prod = u64::from(2_939_745u32) * u64::from(cd);
    let cyear = (prod >> 32) as u32;
    let ayday = (prod as u32) / 2_939_745 / 4;
    // ayday.split()
    let dd = 2141u32.wrapping_mul(ayday).wrapping_add(197_913);
    let amonth = i64::from(dd >> 16);
    let mday = 1 + i64::from((dd & 0xFFFF) / 2141);
    let jan_feb = i64::from(u64::from(ayday) >= MARCH_THRU_DECEMBER);
    let year = (century.wrapping_mul(100).wrapping_sub(ABSOLUTE_YEARS)).cast_signed()
        + i64::from(cyear)
        + jan_feb;
    let leap = i64::from(cyear.is_multiple_of(4) && (cyear != 0 || century.is_multiple_of(4)));
    Civil {
        year,
        month: amonth - jan_feb * 12,
        day: mday,
        yday: i64::from(ayday) + (1 + 31 + 28) + (leap & !jan_feb) - 365 * jan_feb,
    }
}

/// Day of week, Sunday = 0.
pub(crate) fn weekday(abs: u64) -> usize {
    let days = abs / SECONDS_PER_DAY.cast_unsigned();
    // Result is < 7.
    usize::try_from(days.wrapping_add(3) % 7).unwrap_or(0)
}

/// Hour, minute and second within the day.
pub(crate) fn clock(abs: u64) -> (i64, i64, i64) {
    let mut sec = (abs % SECONDS_PER_DAY.cast_unsigned()).cast_signed();
    let hour = sec / SECONDS_PER_HOUR;
    sec -= hour * SECONDS_PER_HOUR;
    let min = sec / SECONDS_PER_MINUTE;
    sec -= min * SECONDS_PER_MINUTE;
    (hour, min, sec)
}

pub(crate) fn is_leap(year: i64) -> bool {
    let mask = if year % 25 != 0 { 3 } else { 0xf };
    year & mask == 0
}

pub(crate) fn days_before(m: i64) -> i64 {
    let adj = if m >= 3 { -2 } else { 0 };
    (214 * m - 211) / 7 + adj
}

pub(crate) fn days_in(m: i64, year: i64) -> i64 {
    if m == 2 {
        return if is_leap(year) { 29 } else { 28 };
    }
    30 + ((m + (m >> 3)) & 1)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn epoch() {
        let t = Time::unix(0, 0);
        let c = civil(t.abs());
        assert_eq!((c.year, c.month, c.day, c.yday), (1970, 1, 1, 1));
        assert_eq!(weekday(t.abs()), 4);
        let t = date_utc(2006, 1, 2, 15, 4, 5, 0);
        assert_eq!(t.unix_sec(), 1_136_214_245);
    }
}
