//! `struct`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};

use crate::arg::fail;

pub fn package() -> Package {
    Package::new("struct")
        .validator("MinFields", &[Kind::STRUCT, Kind::INT], |c| {
            let (n, min) = count(c)?;
            if n >= min {
                return Ok(Val::bool(true));
            }
            // Go: incomplete while the struct may still gain the fields it lacks.
            let (open, optional) = c.struct_growth(&c.arg(0));
            let growable = open || n + i64::try_from(optional).unwrap_or(i64::MAX) >= min;
            let msg = format!("len(fields) < MinFields({min}) ({n} < {min})");
            if growable && c.in_validator() {
                let mut e = CallError::raw(msg);
                e.incomplete = true;
                return Err(e);
            }
            fail(c, || msg)
        })
        .validator("MaxFields", &[Kind::STRUCT, Kind::INT], |c| {
            let (n, max) = count(c)?;
            if n <= max {
                return Ok(Val::bool(true));
            }
            fail(c, || {
                format!("len(fields) > MaxFields({max}) ({n} > {max})")
            })
        })
}

fn count(c: &mut Call<'_>) -> Result<(i64, i64), CallError> {
    let n = c.fields(0)?.len();
    Ok((i64::try_from(n).unwrap_or(i64::MAX), c.int(1)?))
}
