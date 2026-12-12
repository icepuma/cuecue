//! CUE's `regexp` package: Go RE2 syntax and semantics on top of the `regex` crate.
//!
//! Patterns are parsed by a port of Go's `regexp/syntax` (same errors, same flag and class
//! semantics) and translated to `regex` syntax; match iteration and `$name` expansion follow
//! Go's `regexp` package. Compiled patterns are cached (bounded, thread-safe).

mod syntax;
mod tables;

use crate::StdError;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

/// A compiled pattern with Go's capture-group names.
#[derive(Debug)]
pub struct Regexp {
    re: regex::Regex,
    names: Vec<String>,
}

impl Regexp {
    /// Compiles `pattern` with Go's `regexp.Compile` rules. Prefer [`compile_cached`].
    pub fn compile(pattern: &str) -> Result<Regexp, StdError> {
        let t = syntax::translate(pattern)?;
        let re = regex::RegexBuilder::new(&t.pattern)
            .nest_limit(4 * 1000 + 64)
            .size_limit(64 << 20)
            .build()
            .map_err(|e| StdError::new(format!("error parsing regexp: {e}")))?;
        Ok(Regexp { re, names: t.names })
    }

    /// Go's `Regexp.MatchString`.
    pub fn is_match(&self, s: &str) -> bool {
        self.re.is_match(s)
    }

    /// Number of matches returned by Go’s `FindAllString` with a negative limit.
    pub fn count(&self, s: &str) -> usize {
        let mut n = 0;
        each_match(self, s, -1, |_| n += 1);
        n
    }

    /// Go's `SubexpNames`: index 0 is the whole match.
    pub fn names(&self) -> &[String] {
        &self.names
    }
}

/// Upper bound on cached patterns; the cache is cleared when it fills up.
const CACHE_CAPACITY: usize = 512;

/// Compiles `pattern`, reusing an earlier compilation of the same pattern.
pub fn compile_cached(pattern: &str) -> Result<Arc<Regexp>, StdError> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Regexp>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some(re) = cache.lock().ok().and_then(|c| c.get(pattern).cloned()) {
        return Ok(re);
    }
    let re = Arc::new(Regexp::compile(pattern)?);
    if let Ok(mut c) = cache.lock() {
        // ponytail: clear-all eviction keeps the bound with no bookkeeping; switch to LRU if
        // workloads cycle through more than CACHE_CAPACITY patterns.
        if c.len() >= CACHE_CAPACITY {
            c.clear();
        }
        c.insert(pattern.to_owned(), Arc::clone(&re));
    }
    Ok(re)
}

fn no_match() -> StdError {
    StdError::new("no match")
}

/// Go's `allMatches`: up to `n` (all if `n < 0`) successive non-overlapping matches, where an
/// empty match directly after the previous match is skipped.
fn each_match<'h>(re: &Regexp, s: &'h str, n: i64, mut f: impl FnMut(regex::Match<'h>)) {
    let mut left = if n < 0 { u64::MAX } else { n.unsigned_abs() };
    let (mut pos, mut prev_end) = (0usize, None);
    while left > 0 && pos <= s.len() {
        let Some(m) = re.re.find_at(s, pos) else {
            break;
        };
        let accept = if m.end() == pos {
            let skip = prev_end == Some(m.start());
            pos += s[pos..].chars().next().map_or(1, char::len_utf8);
            !skip
        } else {
            pos = m.end();
            true
        };
        prev_end = Some(m.end());
        if accept {
            f(m);
            left -= 1;
        }
    }
}

/// The groups of a match found by [`each_match`] (the search from its start finds it again).
fn captures_of<'h>(re: &Regexp, s: &'h str, m: regex::Match<'h>) -> Option<regex::Captures<'h>> {
    re.re.captures_at(s, m.start())
}

fn group<'h>(c: &regex::Captures<'h>, i: usize) -> &'h str {
    c.get(i).map_or("", |m| m.as_str())
}

fn named<'h, 'r>(re: &'r Regexp, c: &regex::Captures<'h>) -> BTreeMap<&'r str, &'h str> {
    let mut out = BTreeMap::new();
    for (i, name) in re.names.iter().enumerate() {
        if !name.is_empty() {
            out.insert(name.as_str(), group(c, i));
        }
    }
    out
}

/// `regexp.Find`: the leftmost match.
pub fn find<'h>(pattern: &str, s: &'h str) -> Result<&'h str, StdError> {
    let re = compile_cached(pattern)?;
    re.re.find(s).map(|m| m.as_str()).ok_or_else(no_match)
}

/// `regexp.FindAll`: up to `n` successive matches (all if `n < 0`).
pub fn find_all<'h>(pattern: &str, s: &'h str, n: i64) -> Result<Vec<&'h str>, StdError> {
    let re = compile_cached(pattern)?;
    let mut out = Vec::new();
    each_match(&re, s, n, |m| out.push(m.as_str()));
    if out.is_empty() {
        Err(no_match())
    } else {
        Ok(out)
    }
}

/// `regexp.FindSubmatch`: the leftmost match and its groups (`""` for groups that did not
/// participate).
pub fn find_submatch<'h>(pattern: &str, s: &'h str) -> Result<Vec<&'h str>, StdError> {
    let re = compile_cached(pattern)?;
    let c = re.re.captures(s).ok_or_else(no_match)?;
    Ok((0..c.len()).map(|i| group(&c, i)).collect())
}

/// `regexp.FindAllSubmatch`.
pub fn find_all_submatch<'h>(
    pattern: &str,
    s: &'h str,
    n: i64,
) -> Result<Vec<Vec<&'h str>>, StdError> {
    let re = compile_cached(pattern)?;
    let mut out = Vec::new();
    each_match(&re, s, n, |m| {
        if let Some(c) = captures_of(&re, s, m) {
            out.push((0..c.len()).map(|i| group(&c, i)).collect());
        }
    });
    if out.is_empty() {
        Err(no_match())
    } else {
        Ok(out)
    }
}

/// `regexp.FindNamedSubmatch`: named groups of the leftmost match (a later group wins over an
/// earlier one with the same name, as in Go).
pub fn find_named_submatch<'h>(
    pattern: &str,
    s: &'h str,
) -> Result<BTreeMap<String, &'h str>, StdError> {
    let re = compile_cached(pattern)?;
    let c = re.re.captures(s).ok_or_else(no_match)?;
    Ok(named(&re, &c)
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect())
}

/// `regexp.FindAllNamedSubmatch`.
pub fn find_all_named_submatch<'h>(
    pattern: &str,
    s: &'h str,
    n: i64,
) -> Result<Vec<BTreeMap<String, &'h str>>, StdError> {
    let re = compile_cached(pattern)?;
    let mut out = Vec::new();
    each_match(&re, s, n, |m| {
        if let Some(c) = captures_of(&re, s, m) {
            out.push(
                named(&re, &c)
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
            );
        }
    });
    if out.is_empty() {
        Err(no_match())
    } else {
        Ok(out)
    }
}

/// Go's `replaceAll` loop; `repl` appends the replacement for one match.
fn replace_with(
    re: &Regexp,
    src: &str,
    mut repl: impl FnMut(&mut String, &regex::Captures<'_>),
) -> String {
    let mut out = String::with_capacity(src.len());
    let (mut last_end, mut search) = (0usize, 0usize);
    while search <= src.len() {
        let Some(c) = re.re.captures_at(src, search) else {
            break;
        };
        let Some(m) = c.get(0) else { break };
        out.push_str(&src[last_end..m.start()]);
        if m.end() > last_end || m.start() == 0 {
            repl(&mut out, &c);
        }
        last_end = m.end();
        let width = src[search..].chars().next().map_or(0, char::len_utf8);
        if search + width > m.end() {
            search += width;
        } else if search + 1 > m.end() {
            search += 1;
        } else {
            search = m.end();
        }
    }
    out.push_str(&src[last_end..]);
    out
}

/// `regexp.ReplaceAll`: replaces every match, expanding `$1`, `$name`, `${name}` and `$$`.
pub fn replace_all(pattern: &str, src: &str, repl: &str) -> Result<String, StdError> {
    let re = compile_cached(pattern)?;
    Ok(replace_with(&re, src, |out, c| expand(&re, out, repl, c)))
}

/// `regexp.ReplaceAllLiteral`: replaces every match with `repl` verbatim.
pub fn replace_all_literal(pattern: &str, src: &str, repl: &str) -> Result<String, StdError> {
    let re = compile_cached(pattern)?;
    Ok(replace_with(&re, src, |out, _| out.push_str(repl)))
}

/// Go's `Regexp.expand`.
fn expand(re: &Regexp, out: &mut String, template: &str, c: &regex::Captures<'_>) {
    let mut t = template;
    while let Some(i) = t.find('$') {
        out.push_str(&t[..i]);
        t = &t[i + 1..];
        if let Some(rest) = t.strip_prefix('$') {
            out.push('$');
            t = rest;
            continue;
        }
        let Some((name, num, rest)) = extract(t) else {
            out.push('$');
            continue;
        };
        t = rest;
        let idx = match num {
            Some(n) => Some(n),
            None => (0..re.names.len()).find(|&i| re.names[i] == name && c.get(i).is_some()),
        };
        if let Some(m) = idx.and_then(|i| c.get(i)) {
            out.push_str(m.as_str());
        }
    }
    out.push_str(t);
}

fn is_letter_or_digit(c: char) -> bool {
    let c = u32::from(c);
    let t = tables::LETTER_OR_DIGIT;
    let i = t.partition_point(|&(_, hi)| hi < c);
    t.get(i).is_some_and(|&(lo, _)| lo <= c)
}

/// Go's `extract`: the group name or number after a `$`, and the rest of the template.
fn extract(s: &str) -> Option<(&str, Option<usize>, &str)> {
    let (brace, body) = match s.strip_prefix('{') {
        Some(b) => (true, b),
        None => (false, s),
    };
    let len = body
        .char_indices()
        .find(|&(_, c)| !(c == '_' || is_letter_or_digit(c)))
        .map_or(body.len(), |(i, _)| i);
    if len == 0 {
        return None;
    }
    let name = &body[..len];
    let mut rest = &body[len..];
    if brace {
        rest = rest.strip_prefix('}')?;
    }
    let mut num: Option<usize> = Some(0);
    for d in name.bytes() {
        num = match num {
            Some(n) if d.is_ascii_digit() && n < 100_000_000 => {
                Some(n * 10 + usize::from(d - b'0'))
            }
            _ => None,
        };
    }
    if name.len() > 1 && name.starts_with('0') {
        num = None;
    }
    Some((name, num, rest))
}

/// `regexp.Valid` (also a validator): whether `pattern` compiles; the error says why not.
pub fn valid(pattern: &str) -> Result<bool, StdError> {
    compile_cached(pattern).map(|_| true)
}

/// `regexp.Match`: whether `s` contains a match of `pattern`.
pub fn match_(pattern: &str, s: &str) -> Result<bool, StdError> {
    Ok(compile_cached(pattern)?.is_match(s))
}

/// `regexp.QuoteMeta`: escapes `\.+*?()|[]{}^$`.
pub fn quote_meta(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_iteration() {
        assert_eq!(find_all("a*", "baaac", -1), Ok(vec!["", "aaa", ""]));
        assert_eq!(replace_all("a*", "baaac", "-").as_deref(), Ok("-b-c-"));
        assert_eq!(
            replace_all("(?P<x>b)", "abc", "[$x$1${x}$$]").as_deref(),
            Ok("a[bbb$]c")
        );
        assert_eq!(replace_all("b", "abc", "$1x").as_deref(), Ok("ac"));
    }

    #[test]
    fn cache_is_shared() {
        let a = compile_cached("x+").ok();
        let b = compile_cached("x+").ok();
        assert!(a.zip(b).is_some_and(|(a, b)| Arc::ptr_eq(&a, &b)));
    }
}
