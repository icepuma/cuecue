//! `regexp`.

use std::collections::BTreeMap;

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::text::regexp as re;

use crate::arg::{std, string_list, verr};

const S: Kind = Kind::STRING;
const I: Kind = Kind::INT;
const L: Kind = Kind::LIST;

fn ps(c: &mut Call<'_>) -> Result<(String, String), CallError> {
    Ok((c.string(0)?, c.string(1)?))
}

fn named(c: &mut Call<'_>, m: BTreeMap<String, &str>) -> Val {
    let f = m.into_iter().map(|(k, v)| (k, Val::string(v))).collect();
    c.make_struct(f)
}

pub fn package() -> Package {
    Package::new("regexp")
        .func("Find", &[S, S], S, |c| {
            let (p, s) = ps(c)?;
            Ok(Val::string(re::find(&p, &s).map_err(std)?))
        })
        .func("FindAll", &[S, S, I], L, |c| {
            let (p, s) = ps(c)?;
            let n = c.int(2)?;
            let m = re::find_all(&p, &s, n).map_err(std)?;
            Ok(string_list(c, &m))
        })
        .func("FindAllNamedSubmatch", &[S, S, I], L, |c| {
            let (p, s) = ps(c)?;
            let n = c.int(2)?;
            let ms = re::find_all_named_submatch(&p, &s, n).map_err(std)?;
            let v = ms.into_iter().map(|m| named(c, m)).collect();
            Ok(c.make_list(v))
        })
        .func("FindAllSubmatch", &[S, S, I], L, |c| {
            let (p, s) = ps(c)?;
            let n = c.int(2)?;
            let ms = re::find_all_submatch(&p, &s, n).map_err(std)?;
            let v = ms.iter().map(|m| string_list(c, m)).collect();
            Ok(c.make_list(v))
        })
        .func("FindNamedSubmatch", &[S, S], Kind::STRUCT, |c| {
            let (p, s) = ps(c)?;
            let m = re::find_named_submatch(&p, &s).map_err(std)?;
            Ok(named(c, m))
        })
        .func("FindSubmatch", &[S, S], L, |c| {
            let (p, s) = ps(c)?;
            let m = re::find_submatch(&p, &s).map_err(std)?;
            Ok(string_list(c, &m))
        })
        .func("ReplaceAll", &[S, S, S], S, |c| {
            let (p, s) = ps(c)?;
            let r = c.string(2)?;
            Ok(Val::string(re::replace_all(&p, &s, &r).map_err(std)?))
        })
        .func("ReplaceAllLiteral", &[S, S, S], S, |c| {
            let (p, s) = ps(c)?;
            let r = c.string(2)?;
            Ok(Val::string(
                re::replace_all_literal(&p, &s, &r).map_err(std)?,
            ))
        })
        .validator("Valid", &[S], |c| {
            Ok(Val::bool(
                re::valid(&c.string(0)?).map_err(|e| verr(c, std(e)))?,
            ))
        })
        .validator("Match", &[S, S], |c| {
            let (p, s) = ps(c)?;
            Ok(Val::bool(re::match_(&p, &s).map_err(std)?))
        })
        .func("QuoteMeta", &[S], S, |c| {
            Ok(Val::string(re::quote_meta(&c.string(0)?)))
        })
}
