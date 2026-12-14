//! `strings`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::text::strings as s;

use crate::arg::{std, string_args, string_list};

const S: Kind = Kind::STRING;
const I: Kind = Kind::INT;
/// `bytes | string` parameters: the evaluator accepts strings for `bytes`.
const BS: Kind = Kind::BYTES;

type R = Result<Val, CallError>;

fn str2(c: &mut Call<'_>) -> Result<(String, String), CallError> {
    Ok((c.string(0)?, c.string(1)?))
}

pub fn package() -> Package {
    Package::new("strings")
        .func("ByteAt", &[BS, I], I, |c| {
            let b = c.bytes(0)?;
            let i = c.int(1)?;
            Ok(Val::int(i64::from(s::byte_at(&b, i).map_err(std)?)))
        })
        .func("ByteSlice", &[BS, I, I], Kind::BYTES, |c| {
            let b = c.bytes(0)?;
            let (i, j) = (c.int(1)?, c.int(2)?);
            Ok(Val::bytes(s::byte_slice(&b, i, j).map_err(std)?))
        })
        .func("Runes", &[S], Kind::LIST, |c| {
            let text = c.string(0)?;
            c.check_list_size(text.chars().count())?;
            let v = text
                .chars()
                .map(|r| Val::int(i64::from(u32::from(r))))
                .collect();
            Ok(c.make_list(v))
        })
        .func("Repeat", &[S, I], S, |c| {
            let x = c.string(0)?;
            let count = c.int(1)?;
            if (0..=s::MAX_REPEAT_COUNT).contains(&count) {
                c.check_string_size(
                    x.len()
                        .saturating_mul(usize::try_from(count).unwrap_or(usize::MAX)),
                )?;
            }
            Ok(Val::string(s::repeat(&x, count).map_err(std)?))
        })
        .validator("MinRunes", &[S, I], |c| {
            let x = c.string(0)?;
            Ok(Val::bool(s::min_runes(&x, c.int(1)?)))
        })
        .validator("MaxRunes", &[S, I], |c| {
            let x = c.string(0)?;
            Ok(Val::bool(s::max_runes(&x, c.int(1)?)))
        })
        .func("ToTitle", &[S], S, |c| {
            Ok(Val::string(s::to_title(&c.string(0)?)))
        })
        .func("ToCamel", &[S], S, |c| {
            Ok(Val::string(s::to_camel(&c.string(0)?)))
        })
        .func("SliceRunes", &[S, I, I], S, |c| {
            let x = c.string(0)?;
            let (i, j) = (c.int(1)?, c.int(2)?);
            Ok(Val::string(s::slice_runes(&x, i, j).map_err(std)?))
        })
        .func("Compare", &[S, S], I, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::int(s::compare(&a, &b)))
        })
        .func("Count", &[S, S], I, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::int(s::count(&a, &b)))
        })
        .validator("Contains", &[S, S], |c| {
            let (a, b) = str2(c)?;
            Ok(Val::bool(s::contains(&a, &b)))
        })
        .validator("ContainsAny", &[S, S], |c| {
            let (a, b) = str2(c)?;
            Ok(Val::bool(s::contains_any(&a, &b)))
        })
        .func("LastIndex", &[S, S], I, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::int(s::last_index(&a, &b)))
        })
        .func("IndexAny", &[S, S], I, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::int(s::index_any(&a, &b)))
        })
        .func("LastIndexAny", &[S, S], I, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::int(s::last_index_any(&a, &b)))
        })
        .func("SplitN", &[S, S, I], Kind::LIST, |c| split(c, false))
        .func("SplitAfterN", &[S, S, I], Kind::LIST, |c| split(c, true))
        .func("Split", &[S, S], Kind::LIST, |c| split(c, false))
        .func("SplitAfter", &[S, S], Kind::LIST, |c| split(c, true))
        .func("Fields", &[S], Kind::LIST, |c| {
            let a = c.string(0)?;
            c.check_list_size(a.split_whitespace().count())?;
            Ok(string_list(c, &s::fields(&a)))
        })
        .func("Join", &[Kind::LIST, S], S, join)
        .validator("HasPrefix", &[S, S], |c| {
            let (a, b) = str2(c)?;
            Ok(Val::bool(s::has_prefix(&a, &b)))
        })
        .validator("HasSuffix", &[S, S], |c| {
            let (a, b) = str2(c)?;
            Ok(Val::bool(s::has_suffix(&a, &b)))
        })
        .func("ToUpper", &[S], S, |c| {
            Ok(Val::string(s::to_upper(&c.string(0)?)))
        })
        .func("ToLower", &[S], S, |c| {
            Ok(Val::string(s::to_lower(&c.string(0)?)))
        })
        .func("Trim", &[S, S], S, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::string(s::trim(&a, &b)))
        })
        .func("TrimLeft", &[S, S], S, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::string(s::trim_left(&a, &b)))
        })
        .func("TrimRight", &[S, S], S, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::string(s::trim_right(&a, &b)))
        })
        .func("TrimSpace", &[S], S, |c| {
            Ok(Val::string(s::trim_space(&c.string(0)?)))
        })
        .func("TrimPrefix", &[S, S], S, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::string(s::trim_prefix(&a, &b)))
        })
        .func("TrimSuffix", &[S, S], S, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::string(s::trim_suffix(&a, &b)))
        })
        .func("Replace", &[S, S, S, I], S, |c| {
            let (a, b) = str2(c)?;
            let (new, n) = (c.string(2)?, c.int(3)?);
            if new.len() > b.len() && n != 0 {
                let limit = usize::try_from(n).unwrap_or(usize::MAX);
                let matches = a.matches(&b).take(limit).count();
                let extra = (new.len() - b.len()).saturating_mul(matches);
                c.check_string_size(a.len().saturating_add(extra))?;
            }
            Ok(Val::string(s::replace(&a, &b, &new, n)))
        })
        .func("Index", &[S, S], I, |c| {
            let (a, b) = str2(c)?;
            Ok(Val::int(s::index(&a, &b)))
        })
}

fn split(c: &mut Call<'_>, keep_sep: bool) -> R {
    let (text, sep) = str2(c)?;
    let n = if c.len() == 3 { c.int(2)? } else { -1 };
    let limit = usize::try_from(n).unwrap_or(usize::MAX);
    let len = if sep.is_empty() {
        text.chars().count().min(limit)
    } else {
        text.split(&sep).take(limit).count()
    };
    c.check_list_size(len)?;
    let items = if keep_sep {
        s::split_after_n(&text, &sep, n)
    } else {
        s::split_n(&text, &sep, n)
    };
    Ok(string_list(c, &items))
}

fn join(c: &mut Call<'_>) -> R {
    let l = string_args(c, 0)?;
    let sep = c.string(1)?;
    let separators = sep.len().saturating_mul(l.len().saturating_sub(1));
    let bytes = l.iter().fold(separators, |n, s| n.saturating_add(s.len()));
    c.check_string_size(bytes)?;
    Ok(Val::string(s::join(&l, &sep)))
}
