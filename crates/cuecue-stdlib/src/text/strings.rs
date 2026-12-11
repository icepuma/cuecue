//! CUE's `strings` package. Indices are byte offsets and counts are `int`s, as in Go.

use super::unicode::{is_space, to_lower as lower, to_title as title, to_upper as upper};
use crate::StdError;
use std::borrow::Cow;
use std::cmp::Ordering;

/// `adt.MaxRepeatCount`: the largest count `strings.Repeat` accepts.
pub const MAX_REPEAT_COUNT: i64 = 1_000_000;

fn index_out_of_range() -> StdError {
    StdError::new("index out of range")
}

fn to_index(i: i64) -> isize {
    isize::try_from(i).unwrap_or(if i < 0 { isize::MIN } else { isize::MAX })
}

fn to_int(i: usize) -> i64 {
    i64::try_from(i).unwrap_or(i64::MAX)
}

fn opt_index(i: Option<usize>) -> i64 {
    i.map_or(-1, to_int)
}

/// `strings.ByteAt`: the `i`th byte of `b`.
pub fn byte_at(b: &[u8], i: i64) -> Result<u8, StdError> {
    usize::try_from(i)
        .ok()
        .and_then(|i| b.get(i).copied())
        .ok_or_else(index_out_of_range)
}

/// `strings.ByteSlice`: `b[start:end]`.
pub fn byte_slice(b: &[u8], start: i64, end: i64) -> Result<&[u8], StdError> {
    let (s, e) = (to_index(start), to_index(end));
    if s < 0 || s > e || e.unsigned_abs() > b.len() {
        return Err(index_out_of_range());
    }
    Ok(&b[s.unsigned_abs()..e.unsigned_abs()])
}

/// `strings.Runes`: the code points of `s`.
pub fn runes(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// `strings.Repeat`: `count` copies of `s`.
pub fn repeat(s: &str, count: i64) -> Result<String, StdError> {
    if count < 0 {
        return Err(StdError::new("negative count"));
    }
    if count > MAX_REPEAT_COUNT {
        return Err(StdError::new(format!(
            "count {count} exceeds limit of {MAX_REPEAT_COUNT}"
        )));
    }
    Ok(s.repeat(count.unsigned_abs().try_into().unwrap_or(usize::MAX)))
}

/// `strings.MinRunes` (also a validator): `s` has at least `min` code points.
pub fn min_runes(s: &str, min: i64) -> bool {
    to_int(s.chars().count()) >= min
}

/// `strings.MaxRunes` (also a validator): `s` has at most `max` code points.
pub fn max_runes(s: &str, max: i64) -> bool {
    to_int(s.chars().count()) <= max
}

/// Maps the first rune of every word (a rune following white space, or the first rune).
fn map_word_starts(s: &str, f: fn(char) -> char) -> String {
    let mut prev = ' ';
    s.chars()
        .map(|c| {
            let out = if is_space(prev) { f(c) } else { c };
            prev = c;
            out
        })
        .collect()
}

/// `strings.ToTitle`: maps the first letter of each word to title case (CUE's own definition,
/// not Go's `strings.ToTitle`).
pub fn to_title(s: &str) -> String {
    map_word_starts(s, title)
}

/// `strings.ToCamel`: maps the first letter of each word to lower case.
pub fn to_camel(s: &str) -> String {
    map_word_starts(s, lower)
}

/// `strings.SliceRunes`: the code points `start..end` of `s`.
pub fn slice_runes(s: &str, start: i64, end: i64) -> Result<&str, StdError> {
    let n = to_int(s.chars().count());
    if start < 0 || start > end || end > n {
        return Err(index_out_of_range());
    }
    let byte = |i: i64| {
        s.char_indices()
            .nth(usize::try_from(i).unwrap_or(usize::MAX))
            .map_or(s.len(), |(b, _)| b)
    };
    let b = byte(start);
    let e = b + s[b..]
        .char_indices()
        .nth(usize::try_from(end - start).unwrap_or(usize::MAX))
        .map_or(s.len() - b, |(i, _)| i);
    Ok(&s[b..e])
}

/// `strings.Compare`: -1, 0 or +1.
pub fn compare(a: &str, b: &str) -> i64 {
    match a.cmp(b) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// `strings.Count`: non-overlapping instances of `substr`; `1 + runes` for an empty `substr`.
pub fn count(s: &str, substr: &str) -> i64 {
    if substr.is_empty() {
        return to_int(s.chars().count() + 1);
    }
    to_int(s.matches(substr).count())
}

/// `strings.Contains`.
pub fn contains(s: &str, substr: &str) -> bool {
    s.contains(substr)
}

/// `strings.ContainsAny`: any code point of `chars` occurs in `s`.
pub fn contains_any(s: &str, chars: &str) -> bool {
    index_any(s, chars) >= 0
}

/// `strings.Index`: byte index of the first `substr`, or -1.
pub fn index(s: &str, substr: &str) -> i64 {
    opt_index(s.find(substr))
}

/// `strings.LastIndex`: byte index of the last `substr`, or -1.
pub fn last_index(s: &str, substr: &str) -> i64 {
    opt_index(s.rfind(substr))
}

/// `strings.IndexAny`: byte index of the first code point from `chars`, or -1.
pub fn index_any(s: &str, chars: &str) -> i64 {
    if chars.is_empty() {
        return -1;
    }
    opt_index(s.find(|c| chars.contains(c)))
}

/// `strings.LastIndexAny`: byte index of the last code point from `chars`, or -1.
pub fn last_index_any(s: &str, chars: &str) -> i64 {
    if chars.is_empty() {
        return -1;
    }
    opt_index(s.rfind(|c| chars.contains(c)))
}

/// Go's `genSplit`: `keep_sep` keeps the separator at the end of each piece (`SplitAfter`).
fn gen_split<'a>(s: &'a str, sep: &str, keep_sep: bool, n: i64) -> Vec<&'a str> {
    if n == 0 {
        return Vec::new();
    }
    if sep.is_empty() {
        return explode(s, n);
    }
    let limit = if n < 0 {
        usize::MAX
    } else {
        usize::try_from(n).unwrap_or(usize::MAX)
    };
    let mut out = Vec::new();
    let mut rest = s;
    while out.len() + 1 < limit {
        let Some(m) = rest.find(sep) else { break };
        let end = if keep_sep { m + sep.len() } else { m };
        out.push(&rest[..end]);
        rest = &rest[m + sep.len()..];
    }
    out.push(rest);
    out
}

/// Go's `explode`: splits `s` into at most `n` single-code-point pieces (the last keeps the rest).
fn explode(s: &str, n: i64) -> Vec<&str> {
    let l = s.chars().count();
    let n = if n < 0 {
        l
    } else {
        usize::try_from(n).unwrap_or(usize::MAX).min(l)
    };
    let mut out = Vec::with_capacity(n);
    let mut rest = s;
    for _ in 1..n {
        let w = rest.chars().next().map_or(0, char::len_utf8);
        out.push(&rest[..w]);
        rest = &rest[w..];
    }
    if n > 0 {
        out.push(rest);
    }
    out
}

/// `strings.SplitN`.
pub fn split_n<'a>(s: &'a str, sep: &str, n: i64) -> Vec<&'a str> {
    gen_split(s, sep, false, n)
}

/// `strings.SplitAfterN`.
pub fn split_after_n<'a>(s: &'a str, sep: &str, n: i64) -> Vec<&'a str> {
    gen_split(s, sep, true, n)
}

/// `strings.Split`.
pub fn split<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    gen_split(s, sep, false, -1)
}

/// `strings.SplitAfter`.
pub fn split_after<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    gen_split(s, sep, true, -1)
}

/// `strings.Fields`: `s` split around runs of Unicode white space.
pub fn fields(s: &str) -> Vec<&str> {
    s.split_whitespace().collect()
}

/// `strings.Join`.
pub fn join<S: AsRef<str>>(elems: &[S], sep: &str) -> String {
    let mut out = String::with_capacity(
        elems.iter().map(|e| e.as_ref().len()).sum::<usize>()
            + sep.len() * elems.len().saturating_sub(1),
    );
    for (i, e) in elems.iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(e.as_ref());
    }
    out
}

/// `strings.HasPrefix`.
pub fn has_prefix(s: &str, prefix: &str) -> bool {
    s.starts_with(prefix)
}

/// `strings.HasSuffix`.
pub fn has_suffix(s: &str, suffix: &str) -> bool {
    s.ends_with(suffix)
}

fn map_chars(s: &str, f: fn(char) -> char) -> Cow<'_, str> {
    match s.char_indices().find(|&(_, c)| f(c) != c) {
        None => Cow::Borrowed(s),
        Some((i, _)) => {
            let mut out = String::with_capacity(s.len());
            out.push_str(&s[..i]);
            out.extend(s[i..].chars().map(f));
            Cow::Owned(out)
        }
    }
}

/// `strings.ToUpper` (Go's simple, one-to-one case mapping: `ß` stays `ß`).
pub fn to_upper(s: &str) -> Cow<'_, str> {
    map_chars(s, upper)
}

/// `strings.ToLower` (simple case mapping).
pub fn to_lower(s: &str) -> Cow<'_, str> {
    map_chars(s, lower)
}

/// `strings.Trim`: strips leading and trailing code points contained in `cutset`.
pub fn trim<'a>(s: &'a str, cutset: &str) -> &'a str {
    s.trim_matches(|c| cutset.contains(c))
}

/// `strings.TrimLeft`.
pub fn trim_left<'a>(s: &'a str, cutset: &str) -> &'a str {
    s.trim_start_matches(|c| cutset.contains(c))
}

/// `strings.TrimRight`.
pub fn trim_right<'a>(s: &'a str, cutset: &str) -> &'a str {
    s.trim_end_matches(|c| cutset.contains(c))
}

/// `strings.TrimSpace`.
pub fn trim_space(s: &str) -> &str {
    s.trim()
}

/// `strings.TrimPrefix`.
pub fn trim_prefix<'a>(s: &'a str, prefix: &str) -> &'a str {
    s.strip_prefix(prefix).unwrap_or(s)
}

/// `strings.TrimSuffix`.
pub fn trim_suffix<'a>(s: &'a str, suffix: &str) -> &'a str {
    s.strip_suffix(suffix).unwrap_or(s)
}

/// `strings.Replace`: replaces the first `n` (all if `n < 0`) instances of `old`. An empty `old`
/// matches before every code point and at the end.
pub fn replace<'a>(s: &'a str, old: &str, new: &str, n: i64) -> Cow<'a, str> {
    if old == new || n == 0 {
        return Cow::Borrowed(s);
    }
    let limit = usize::try_from(n).unwrap_or(usize::MAX);
    if old.is_empty() {
        let mut out = String::with_capacity(s.len() + new.len() * (s.len() + 1));
        let mut done = 0;
        for (i, c) in s.char_indices() {
            if done == limit {
                out.push_str(&s[i..]);
                return Cow::Owned(out);
            }
            out.push_str(new);
            out.push(c);
            done += 1;
        }
        if done < limit {
            out.push_str(new);
        }
        return Cow::Owned(out);
    }
    if !s.contains(old) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.replacen(old, new, limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_edges() {
        assert_eq!(split("a,b,c", ","), ["a", "b", "c"]);
        assert_eq!(split("", ","), [""]);
        assert_eq!(split("", ""), Vec::<&str>::new());
        assert_eq!(split_n("a,b,c", ",", 2), ["a", "b,c"]);
        assert_eq!(split_n("a,b", ",", 0), Vec::<&str>::new());
        assert_eq!(split_after("a,b", ","), ["a,", "b"]);
        assert_eq!(split_n("héllo", "", 3), ["h", "é", "llo"]);
    }

    #[test]
    fn replace_empty_old() {
        assert_eq!(replace("ab", "", "-", -1), "-a-b-");
        assert_eq!(replace("ab", "", "-", 2), "-a-b");
        assert_eq!(replace("", "", "-", -1), "-");
    }

    #[test]
    fn slices() {
        assert_eq!(slice_runes("héllo", 1, 3), Ok("él"));
        assert_eq!(slice_runes("héllo", 5, 5), Ok(""));
        assert!(slice_runes("héllo", 2, 6).is_err());
        assert_eq!(byte_slice(b"abc", 1, 3), Ok(&b"bc"[..]));
        assert!(byte_slice(b"abc", -1, 3).is_err());
    }
}
