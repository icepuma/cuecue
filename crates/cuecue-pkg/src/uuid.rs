//! `uuid`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::StdError;
use cuecue_stdlib::uuid as u;

use crate::arg::{big, from_big, std, verr};

const S: Kind = Kind::STRING;

fn s1(c: &mut Call<'_>, f: fn(&str) -> Result<String, StdError>) -> Result<Val, CallError> {
    Ok(Val::string(f(&c.string(0)?).map_err(std)?))
}

pub fn package() -> Package {
    Package::new("uuid")
        .validator("Valid", &[S], |c| {
            u::valid(&c.string(0)?).map_err(|e| verr(c, std(e)))?;
            Ok(Val::bool(true))
        })
        .func("Parse", &[S], S, |c| s1(c, u::parse))
        .func("URN", &[S], S, |c| s1(c, u::urn))
        .func("FromInt", &[Kind::INT], S, |c| {
            Ok(Val::string(u::from_int(&big(c, 0)?).map_err(std)?))
        })
        .func("ToInt", &[S], Kind::INT, |c| {
            Ok(from_big(&u::to_int(&c.string(0)?).map_err(std)?))
        })
        .func("Variant", &[S], Kind::INT, |c| {
            Ok(Val::int(u::variant(&c.string(0)?).map_err(std)?))
        })
        .func("Version", &[S], Kind::INT, |c| {
            Ok(Val::int(u::version(&c.string(0)?).map_err(std)?))
        })
        .func("SHA1", &[S, Kind::BYTES], S, |c| {
            let ns = c.string(0)?;
            Ok(Val::string(u::sha1(&ns, &c.bytes(1)?).map_err(std)?))
        })
        .func("MD5", &[S, Kind::BYTES], S, |c| {
            let ns = c.string(0)?;
            Ok(Val::string(u::md5(&ns, &c.bytes(1)?).map_err(std)?))
        })
        .cue(
            "ns: {
	DNS:  \"6ba7b810-9dad-11d1-80b4-00c04fd430c8\"
	URL:  \"6ba7b811-9dad-11d1-80b4-00c04fd430c8\"
	OID:  \"6ba7b812-9dad-11d1-80b4-00c04fd430c8\"
	X500: \"6ba7b814-9dad-11d1-80b4-00c04fd430c8\"
	Nil:  \"00000000-0000-0000-0000-000000000000\"
}
variants: Invalid:   0
variants: RFC4122:   1
variants: Reserved:  2
variants: Microsoft: 3
variants: Future:    4
",
        )
}
