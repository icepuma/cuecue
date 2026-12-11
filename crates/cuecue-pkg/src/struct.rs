//! `struct`.
//!
//! Go explains a failure (`len(fields) < MinFields(1) (0 < 1)`) only when the function runs as
//! a validator; the builtin API cannot tell a validator run from a call, so these return the
//! call's `false`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};

pub fn package() -> Package {
    Package::new("struct")
        .validator("MinFields", &[Kind::STRUCT, Kind::INT], |c| {
            let (n, min) = count(c)?;
            Ok(Val::bool(n >= min))
        })
        .validator("MaxFields", &[Kind::STRUCT, Kind::INT], |c| {
            let (n, max) = count(c)?;
            Ok(Val::bool(n <= max))
        })
}

fn count(c: &mut Call<'_>) -> Result<(i64, i64), CallError> {
    let n = c.fields(0)?.len();
    Ok((i64::try_from(n).unwrap_or(i64::MAX), c.int(1)?))
}
