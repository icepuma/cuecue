//! `path`.
//!
//! ponytail: Go gives the `os` parameter of most functions a default (`"unix"`); the builtin
//! API has no parameter defaults, so the `os` argument is required here. See the crate report.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::text::path::{self as p, Os};

use crate::arg::{std, string_args, string_list};

const S: Kind = Kind::STRING;

fn os(c: &mut Call<'_>, i: usize) -> Result<Os, CallError> {
    let name = c.string(i)?;
    Os::from_name(&name).ok_or_else(|| CallError::new(format!("invalid OS {name:?}")))
}

/// `f(path, os)` returning a string.
fn s1(c: &mut Call<'_>, f: fn(&str, Os) -> String) -> Result<Val, CallError> {
    let path = c.string(0)?;
    Ok(Val::string(f(&path, os(c, 1)?)))
}

pub fn package() -> Package {
    Package::new("path")
        .func("Split", &[S, S], Kind::LIST, |c| {
            let path = c.string(0)?;
            let parts = p::split(&path, os(c, 1)?);
            Ok(string_list(c, &parts))
        })
        .func("SplitList", &[S, S], Kind::LIST, |c| {
            let path = c.string(0)?;
            let parts = p::split_list(&path, os(c, 1)?);
            Ok(string_list(c, &parts))
        })
        .func("Join", &[Kind::LIST, S], S, |c| {
            let elems = string_args(c, 0)?;
            Ok(Val::string(p::join(&elems, os(c, 1)?)))
        })
        .validator("Match", &[S, S, S], |c| {
            let (pat, name) = (c.string(0)?, c.string(1)?);
            Ok(Val::bool(p::match_(&pat, &name, os(c, 2)?).map_err(std)?))
        })
        .func("Clean", &[S, S], S, |c| s1(c, p::clean))
        .func("ToSlash", &[S, S], S, |c| {
            s1(c, |x, o| p::to_slash(x, o).into_owned())
        })
        .func("FromSlash", &[S, S], S, |c| {
            s1(c, |x, o| p::from_slash(x, o).into_owned())
        })
        .func("Ext", &[S, S], S, |c| s1(c, |x, o| p::ext(x, o).to_owned()))
        .func("Resolve", &[S, S, S], S, |c| {
            let (dir, sub) = (c.string(0)?, c.string(1)?);
            Ok(Val::string(p::resolve(&dir, &sub, os(c, 2)?)))
        })
        .func("Rel", &[S, S, S], S, |c| {
            let (base, targ) = (c.string(0)?, c.string(1)?);
            Ok(Val::string(p::rel(&base, &targ, os(c, 2)?).map_err(std)?))
        })
        .func("Base", &[S, S], S, |c| s1(c, p::base))
        .func("Dir", &[S, S], S, |c| s1(c, p::dir))
        .func("IsAbs", &[S, S], Kind::BOOL, |c| {
            let path = c.string(0)?;
            Ok(Val::bool(p::is_abs(&path, os(c, 1)?)))
        })
        .func("VolumeName", &[S, S], S, |c| {
            s1(c, |x, o| p::volume_name(x, o).into_owned())
        })
        .cue("Unix: \"unix\"\nWindows: \"windows\"\nPlan9: \"plan9\"\n")
}
