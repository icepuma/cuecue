//! `time`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Const, Package, Val};
use cuecue_stdlib::time as t;
use dashu_int::IBig;

use crate::arg::{from_big, int64, std, verr};

pub fn package() -> Package {
    let s = Kind::STRING;
    let i = Kind::INT;
    let mut p = Package::new("time")
        .constant("Nanosecond", Const::Int(t::NANOSECOND))
        .constant("Microsecond", Const::Int(t::MICROSECOND))
        .constant("Millisecond", Const::Int(t::MILLISECOND))
        .constant("Second", Const::Int(t::SECOND))
        .constant("Minute", Const::Int(t::MINUTE))
        .constant("Hour", Const::Int(t::HOUR))
        .validator("Duration", &[s], |c| {
            t::duration(&c.string(0)?).map_err(|e| verr(c, std(e)))?;
            Ok(Val::bool(true))
        })
        .func("FormatDuration", &[i], s, |c| {
            Ok(Val::string(t::format_duration(int64(c, 0)?)))
        })
        .func("ParseDuration", &[s], i, |c| {
            Ok(Val::int(t::parse_duration(&c.string(0)?).map_err(std)?))
        })
        .constant("ANSIC", Const::Str(t::ANSIC))
        .constant("UnixDate", Const::Str(t::UNIX_DATE))
        .constant("RubyDate", Const::Str(t::RUBY_DATE))
        .constant("RFC822", Const::Str(t::RFC822))
        .constant("RFC822Z", Const::Str(t::RFC822Z))
        .constant("RFC850", Const::Str(t::RFC850))
        .constant("RFC1123", Const::Str(t::RFC1123))
        .constant("RFC1123Z", Const::Str(t::RFC1123Z))
        .constant("RFC3339", Const::Str(t::RFC3339))
        .constant("RFC3339Nano", Const::Str(t::RFC3339_NANO))
        .constant("RFC3339Date", Const::Str(t::RFC3339_DATE))
        .constant("Kitchen", Const::Str(t::KITCHEN))
        .constant("Kitchen24", Const::Str(t::KITCHEN24));
    for (name, n) in t::MONTHS.into_iter().chain(t::WEEKDAYS) {
        p = p.constant(name, Const::Int(n));
    }
    p.validator("Time", &[s], |c| {
        t::time(&c.string(0)?).map_err(|e| verr(c, std(e)))?;
        Ok(Val::bool(true))
    })
    .validator("Format", &[s, s], |c| {
        let v = c.string(0)?;
        let layout = c.string(1)?;
        t::format(&v, &layout).map_err(|e| verr(c, std(e)))?;
        Ok(Val::bool(true))
    })
    .func("FormatString", &[s, s], s, |c| {
        let l = c.string(0)?;
        Ok(Val::string(
            t::format_string(&l, &c.string(1)?).map_err(std)?,
        ))
    })
    .func("Parse", &[s, s], s, |c| {
        let l = c.string(0)?;
        Ok(Val::string(t::parse(&l, &c.string(1)?).map_err(std)?))
    })
    .func("Unix", &[i, i], s, |c| {
        let sec = int64(c, 0)?;
        Ok(Val::string(t::unix(sec, int64(c, 1)?)))
    })
    .func("ToUnix", &[s], i, |c| {
        Ok(Val::int(t::to_unix(&c.string(0)?).map_err(std)?))
    })
    .func("ToUnixNano", &[s], i, |c| {
        let n = t::to_unix_nano(&c.string(0)?).map_err(std)?;
        Ok(from_big(&IBig::from(n)))
    })
    .func("Split", &[s], Kind::STRUCT, |c| {
        let p = t::split(&c.string(0)?).map_err(std)?;
        let f = [
            ("year", p.year),
            ("month", p.month),
            ("day", p.day),
            ("hour", p.hour),
            ("minute", p.minute),
            ("second", p.second),
            ("nanosecond", p.nanosecond),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), Val::int(v)))
        .collect();
        Ok(c.make_struct(f))
    })
}
