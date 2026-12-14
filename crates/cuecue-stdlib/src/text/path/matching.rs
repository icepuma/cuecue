//! `path.Match`: shell glob matching, a port of Go's `filepath.Match` with CUE's `**` check.

use super::Os;
use crate::StdError;

fn bad_pattern() -> StdError {
    StdError::new("syntax error in pattern")
}

/// `path.Match`: whether `name` matches the shell pattern `pattern`. On Windows `\` is a
/// separator, not an escape.
pub fn match_(pattern: &str, name: &str, os: Os) -> Result<bool, StdError> {
    let sep = os.separator();
    let mut pattern = pattern.as_bytes();
    let mut name = name.as_bytes();
    'pattern: while !pattern.is_empty() {
        let (star, chunk, rest) = scan_chunk(pattern, os)?;
        pattern = rest;
        if star && chunk.is_empty() {
            return Ok(!name.contains(&sep));
        }
        let (t, ok, err) = match_chunk(chunk, name, os);
        if ok && (t.is_empty() || !pattern.is_empty()) {
            name = t;
            continue;
        }
        if let Some(err) = err {
            return Err(err);
        }
        if star {
            let mut i = 0;
            while i < name.len() && name[i] != sep {
                let (t, ok, err) = match_chunk(chunk, &name[i + 1..], os);
                if ok {
                    if pattern.is_empty() && !t.is_empty() {
                        i += 1;
                        continue;
                    }
                    name = t;
                    continue 'pattern;
                }
                if let Some(err) = err {
                    return Err(err);
                }
                i += 1;
            }
        }
        while !pattern.is_empty() {
            pattern = scan_chunk(pattern, os)?.2;
        }
        return Ok(false);
    }
    Ok(name.is_empty())
}

type Chunk<'a> = (bool, &'a [u8], &'a [u8]);

fn scan_chunk(mut pattern: &[u8], os: Os) -> Result<Chunk<'_>, StdError> {
    let mut star = false;
    if pattern.first() == Some(&b'*') {
        pattern = &pattern[1..];
        star = true;
        if pattern.first() == Some(&b'*') {
            return Err(StdError::new("'**' is not supported in patterns as of yet"));
        }
    }
    let mut in_range = false;
    let mut i = 0;
    while i < pattern.len() {
        match pattern[i] {
            b'\\' if os != Os::Windows && i + 1 < pattern.len() => i += 1,
            b'[' => in_range = true,
            b']' => in_range = false,
            b'*' if !in_range => break,
            _ => {}
        }
        i += 1;
    }
    Ok((star, &pattern[..i], &pattern[i..]))
}

/// Decodes the first UTF-8 sequence of `s` as Go does (an invalid byte is `U+FFFD`, width 1).
fn decode(s: &[u8]) -> (u32, usize) {
    let n = match s.first() {
        None => return (0xFFFD, 0),
        Some(&b) if b < 0x80 => 1,
        Some(&b) if b >= 0xF0 => 4,
        Some(&b) if b >= 0xE0 => 3,
        Some(_) => 2,
    };
    match s.get(..n).and_then(|p| std::str::from_utf8(p).ok()) {
        Some(p) => (p.chars().next().map_or(0xFFFD, u32::from), n),
        None => (0xFFFD, 1),
    }
}

/// Matches `chunk` against the start of `s`: `(rest, ok, error)`.
fn match_chunk<'a>(
    mut chunk: &[u8],
    mut s: &'a [u8],
    os: Os,
) -> (&'a [u8], bool, Option<StdError>) {
    let mut failed = false;
    while !chunk.is_empty() {
        if !failed && s.is_empty() {
            failed = true;
        }
        match chunk[0] {
            b'[' => {
                let mut r = 0;
                if !failed {
                    let (c, n) = decode(s);
                    r = c;
                    s = &s[n..];
                }
                chunk = &chunk[1..];
                let negated = chunk.first() == Some(&b'^');
                if negated {
                    chunk = &chunk[1..];
                }
                let mut matched = false;
                let mut nrange = 0;
                loop {
                    if chunk.first() == Some(&b']') && nrange > 0 {
                        chunk = &chunk[1..];
                        break;
                    }
                    let lo;
                    (lo, chunk) = match get_esc(chunk, os) {
                        Ok(v) => v,
                        Err(e) => return (&[], false, Some(e)),
                    };
                    let mut hi = lo;
                    if chunk[0] == b'-' {
                        (hi, chunk) = match get_esc(&chunk[1..], os) {
                            Ok(v) => v,
                            Err(e) => return (&[], false, Some(e)),
                        };
                    }
                    if lo <= r && r <= hi {
                        matched = true;
                    }
                    nrange += 1;
                }
                if matched == negated {
                    failed = true;
                }
            }
            b'?' => {
                if !failed {
                    if s[0] == os.separator() {
                        failed = true;
                    }
                    s = &s[decode(s).1..];
                }
                chunk = &chunk[1..];
            }
            c => {
                if c == b'\\' && os != Os::Windows {
                    chunk = &chunk[1..];
                    if chunk.is_empty() {
                        return (&[], false, Some(bad_pattern()));
                    }
                }
                if !failed {
                    if chunk[0] != s[0] {
                        failed = true;
                    }
                    s = &s[1..];
                }
                chunk = &chunk[1..];
            }
        }
    }
    if failed {
        return (&[], false, None);
    }
    (s, true, None)
}

fn get_esc(mut chunk: &[u8], os: Os) -> Result<(u32, &[u8]), StdError> {
    if chunk.is_empty() || chunk[0] == b'-' || chunk[0] == b']' {
        return Err(bad_pattern());
    }
    if chunk[0] == b'\\' && os != Os::Windows {
        chunk = &chunk[1..];
        if chunk.is_empty() {
            return Err(bad_pattern());
        }
    }
    let (r, n) = decode(chunk);
    let rest = &chunk[n..];
    if (r == 0xFFFD && n == 1) || rest.is_empty() {
        return Err(bad_pattern());
    }
    Ok((r, rest))
}
