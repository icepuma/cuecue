//! CUE's `path` package: Go's `path/filepath` with the OS as an argument. Paths are handled as
//! bytes; every cut happens at an ASCII separator, so results stay valid UTF-8.

mod matching;

pub use matching::match_;

use crate::StdError;
use std::borrow::Cow;

/// The path flavour. CUE accepts every `GOOS` name; all but `windows` and `plan9` mean [`Os::Unix`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Os {
    #[default]
    Unix,
    Windows,
    Plan9,
}

impl Os {
    /// The OS for a CUE `os` argument, or `None` if CUE would reject the name.
    pub fn from_name(name: &str) -> Option<Os> {
        match name {
            "windows" => Some(Os::Windows),
            "plan9" => Some(Os::Plan9),
            "unix" | "aix" | "android" | "darwin" | "dragonfly" | "freebsd" | "hurd"
            | "illumos" | "ios" | "js" | "linux" | "nacl" | "netbsd" | "openbsd" | "solaris"
            | "zos" => Some(Os::Unix),
            _ => None,
        }
    }

    fn separator(self) -> u8 {
        if self == Os::Windows { b'\\' } else { b'/' }
    }

    fn is_sep(self, b: u8) -> bool {
        b == b'/' || (self == Os::Windows && b == b'\\')
    }

    fn same_word(self, a: &str, b: &str) -> bool {
        if self == Os::Windows {
            go_equal_fold(a, b)
        } else {
            a == b
        }
    }

    fn volume_name_len(self, path: &str) -> usize {
        if self == Os::Windows {
            win_volume_name_len(path.as_bytes())
        } else {
            0
        }
    }
}

/// Go's `strings.EqualFold` (simple Unicode case folding).
fn go_equal_fold(a: &str, b: &str) -> bool {
    a.chars().count() == b.chars().count()
        && a.chars()
            .zip(b.chars())
            .all(|(c, d)| c == d || fold_eq(c, d))
}

/// Whether `c` and `d` are in the same simple case-folding orbit.
fn fold_eq(c: char, d: char) -> bool {
    use super::unicode::{to_lower, to_title, to_upper};
    let variants = |c: char| {
        [
            c,
            to_upper(c),
            to_lower(c),
            to_title(c),
            to_lower(to_upper(c)),
        ]
    };
    variants(c).iter().any(|v| variants(d).contains(v))
}

fn is_slash(b: u8) -> bool {
    b == b'\\' || b == b'/'
}

fn win_volume_name_len(p: &[u8]) -> usize {
    if p.len() >= 2 && p[1] == b':' {
        return 2;
    }
    if p.is_empty() || !is_slash(p[0]) {
        return 0;
    }
    if has_prefix_fold(p, b"\\\\.") || has_prefix_fold(p, b"\\\\?") || has_prefix_fold(p, b"\\??") {
        if p.len() == 3 {
            return 3;
        }
        if has_prefix_fold(&p[4..], b"UNC") {
            return valid_volume_name_len(p, unc_len(p, b"\\\\.\\UNC\\".len()));
        }
        if has_prefix_fold(&p[4..], b"GLOBALROOT") {
            return valid_volume_name_len(p, unc_len(p, b"\\\\?\\GLOBALROOT\\".len()));
        }
        return match p[4..].iter().position(|&b| is_slash(b)) {
            None => valid_volume_name_len(p, p.len()),
            Some(i) => valid_volume_name_len(p, 4 + i),
        };
    }
    if p.len() >= 2 && is_slash(p[1]) {
        return valid_volume_name_len(p, unc_len(p, 2));
    }
    0
}

fn valid_volume_name_len(p: &[u8], n: usize) -> usize {
    if p[..n].split(|&b| is_slash(b)).any(|part| part == b"..") {
        0
    } else {
        n
    }
}

fn has_prefix_fold(s: &[u8], prefix: &[u8]) -> bool {
    if s.len() < prefix.len() {
        return false;
    }
    for (&p, &c) in prefix.iter().zip(s) {
        if is_slash(p) {
            if !is_slash(c) {
                return false;
            }
        } else if !p.eq_ignore_ascii_case(&c) {
            return false;
        }
    }
    s.len() == prefix.len() || is_slash(s[prefix.len()])
}

fn unc_len(p: &[u8], prefix_len: usize) -> usize {
    let mut count = 0;
    for (i, &b) in p.iter().enumerate().skip(prefix_len) {
        if is_slash(b) {
            count += 1;
            if count == 2 {
                return i;
            }
        }
    }
    p.len()
}

fn utf8(b: Vec<u8>) -> String {
    String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// `path.Clean`: the shortest equivalent path, by lexical processing only.
pub fn clean(path: &str, os: Os) -> String {
    let vol_len = os.volume_name_len(path);
    let (vol, p) = path.as_bytes().split_at(vol_len);
    if p.is_empty() {
        if vol_len > 1 && os.is_sep(path.as_bytes()[0]) {
            return from_slash(path, os).into_owned();
        }
        return format!("{path}.");
    }
    let rooted = os.is_sep(p[0]);
    let n = p.len();
    let mut out = LazyBuf {
        path: p,
        buf: Vec::with_capacity(n + 2),
        diverged: false,
    };
    let sep = os.separator();
    let (mut r, mut dotdot) = (0, 0);
    if rooted {
        out.push(sep);
        r = 1;
        dotdot = 1;
    }
    while r < n {
        if os.is_sep(p[r]) || (p[r] == b'.' && (r + 1 == n || os.is_sep(p[r + 1]))) {
            r += 1;
        } else if p[r] == b'.' && p[r + 1] == b'.' && (r + 2 == n || os.is_sep(p[r + 2])) {
            r += 2;
            if out.buf.len() > dotdot {
                let mut w = out.buf.len() - 1;
                while w > dotdot && !os.is_sep(out.buf[w]) {
                    w -= 1;
                }
                out.buf.truncate(w);
            } else if !rooted {
                if !out.buf.is_empty() {
                    out.push(sep);
                }
                out.push(b'.');
                out.push(b'.');
                dotdot = out.buf.len();
            }
        } else {
            if (rooted && out.buf.len() != 1) || (!rooted && !out.buf.is_empty()) {
                out.push(sep);
            }
            while r < n && !os.is_sep(p[r]) {
                out.push(p[r]);
                r += 1;
            }
        }
    }
    if out.buf.is_empty() {
        out.push(b'.');
    }
    let mut out = if os == Os::Windows && vol_len == 0 && out.diverged {
        win_post_clean(out.buf)
    } else {
        out.buf
    };
    if vol_len == 0 {
        return from_slash(&utf8(out), os).into_owned();
    }
    out.splice(0..0, vol.iter().copied());
    from_slash(&utf8(out), os).into_owned()
}

/// Go's `lazybuf`: records whether the output ever diverged from the input, which decides
/// whether Windows' `postClean` runs.
struct LazyBuf<'a> {
    path: &'a [u8],
    buf: Vec<u8>,
    diverged: bool,
}

impl LazyBuf<'_> {
    fn push(&mut self, c: u8) {
        if !self.diverged && self.path.get(self.buf.len()) != Some(&c) {
            self.diverged = true;
        }
        self.buf.push(c);
    }
}

/// Go's `postClean` for Windows: keep a cleaned relative path from turning into a volume name.
fn win_post_clean(mut out: Vec<u8>) -> Vec<u8> {
    for &c in &out {
        if is_slash(c) {
            break;
        }
        if c == b':' {
            out.splice(0..0, *b".\\");
            return out;
        }
    }
    if out.len() >= 3 && is_slash(out[0]) && out[1] == b'?' && out[2] == b'?' {
        out.splice(0..0, *b"\\.");
    }
    out
}

/// `path.ToSlash`: replaces the OS separator with `/`.
pub fn to_slash(path: &str, os: Os) -> Cow<'_, str> {
    if os == Os::Windows && path.contains('\\') {
        Cow::Owned(path.replace('\\', "/"))
    } else {
        Cow::Borrowed(path)
    }
}

/// `path.FromSlash`: replaces `/` with the OS separator.
pub fn from_slash(path: &str, os: Os) -> Cow<'_, str> {
    if os == Os::Windows && path.contains('/') {
        Cow::Owned(path.replace('/', "\\"))
    } else {
        Cow::Borrowed(path)
    }
}

/// `path.SplitList`: splits a `PATH`-style list (Windows honours and strips double quotes).
pub fn split_list(path: &str, os: Os) -> Vec<Cow<'_, str>> {
    if path.is_empty() {
        return Vec::new();
    }
    match os {
        Os::Unix => path.split(':').map(Cow::Borrowed).collect(),
        Os::Plan9 => path.split('\0').map(Cow::Borrowed).collect(),
        Os::Windows => {
            let mut list = Vec::new();
            let (mut start, mut quoted) = (0, false);
            for (i, b) in path.bytes().enumerate() {
                match b {
                    b'"' => quoted = !quoted,
                    b';' if !quoted => {
                        list.push(&path[start..i]);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            list.push(&path[start..]);
            list.into_iter()
                .map(|s| {
                    if s.contains('"') {
                        Cow::Owned(s.replace('"', ""))
                    } else {
                        Cow::Borrowed(s)
                    }
                })
                .collect()
        }
    }
}

/// `path.Split`: `[dir, file]` split after the last separator.
pub fn split(path: &str, os: Os) -> [&str; 2] {
    let vol = os.volume_name_len(path);
    let b = path.as_bytes();
    let mut i = b.len();
    while i > vol && !os.is_sep(b[i - 1]) {
        i -= 1;
    }
    [&path[..i], &path[i..]]
}

/// `path.Join`: joins non-empty elements with the separator and cleans the result.
pub fn join<S: AsRef<str>>(elems: &[S], os: Os) -> String {
    if os != Os::Windows {
        let Some(first) = elems.iter().position(|e| !e.as_ref().is_empty()) else {
            return String::new();
        };
        let joined = super::strings::join(&elems[first..], "/");
        return clean(&joined, os);
    }
    let mut b: Vec<u8> = Vec::new();
    let mut last = 0u8;
    for e in elems {
        let mut e = e.as_ref().as_bytes();
        if b.is_empty() {
        } else if is_slash(last) {
            while let [first, rest @ ..] = e {
                if !is_slash(*first) {
                    break;
                }
                e = rest;
            }
            if b.len() == 1 && e.starts_with(b"??") && (e.len() == 2 || is_slash(e[2])) {
                b.extend_from_slice(b".\\");
            }
        } else if last != b':' {
            b.push(b'\\');
            last = b'\\';
        }
        if let Some(&l) = e.last() {
            b.extend_from_slice(e);
            last = l;
        }
    }
    if b.is_empty() {
        return String::new();
    }
    clean(&utf8(b), os)
}

/// `path.Ext`: the extension of the last element, including the dot.
pub fn ext(path: &str, os: Os) -> &str {
    for (i, &b) in path.as_bytes().iter().enumerate().rev() {
        if os.is_sep(b) {
            break;
        }
        if b == b'.' {
            return &path[i..];
        }
    }
    ""
}

/// `path.Resolve`: `sub` if absolute, otherwise `sub` joined to `dir`.
pub fn resolve(dir: &str, sub: &str, os: Os) -> String {
    if is_abs(sub, os) {
        return clean(sub, os);
    }
    join(&[clean(dir, os).as_str(), sub], os)
}

fn rel_error(targ: &str, base: &str) -> StdError {
    StdError::new(format!("Rel: can't make {targ} relative to {base}"))
}

/// `path.Rel`: a relative path that, joined to `basepath`, is equivalent to `targpath`.
pub fn rel(basepath: &str, targpath: &str, os: Os) -> Result<String, StdError> {
    let base_vol = volume_name(basepath, os);
    let targ_vol = volume_name(targpath, os);
    let base_clean = clean(basepath, os);
    let targ_clean = clean(targpath, os);
    if os.same_word(&targ_clean, &base_clean) {
        return Ok(".".to_owned());
    }
    let sep = char::from(os.separator());
    let sep_str = sep.to_string();
    let mut base = &base_clean[base_vol.len()..];
    let mut targ = &targ_clean[targ_vol.len()..];
    if base == "." {
        base = "";
    } else if base.is_empty() && os.volume_name_len(&base_vol) > 2 {
        base = &sep_str;
    }
    if targ.is_empty() && os.volume_name_len(&targ_vol) > 2 {
        targ = &sep_str;
    }
    let base_slashed = base.starts_with(sep);
    let targ_slashed = targ.starts_with(sep);
    if base_slashed != targ_slashed || !os.same_word(&base_vol, &targ_vol) {
        return Err(rel_error(targpath, basepath));
    }
    let (bb, tb) = (base.as_bytes(), targ.as_bytes());
    let (bl, tl) = (bb.len(), tb.len());
    let (mut b0, mut bi, mut t0, mut ti) = (0, 0, 0, 0);
    let sepb = os.separator();
    loop {
        while bi < bl && bb[bi] != sepb {
            bi += 1;
        }
        while ti < tl && tb[ti] != sepb {
            ti += 1;
        }
        if !os.same_word(&targ[t0..ti], &base[b0..bi]) {
            break;
        }
        if bi < bl {
            bi += 1;
        }
        if ti < tl {
            ti += 1;
        }
        if bi == bl && ti == tl {
            return Ok(".".to_owned());
        }
        b0 = bi;
        t0 = ti;
    }
    if &base[b0..bi] == ".." {
        return Err(rel_error(targpath, basepath));
    }
    if b0 != bl {
        let parents = base[b0..bl].matches(sep).count();
        let mut buf = String::from("..");
        for _ in 0..parents {
            buf.push(sep);
            buf.push_str("..");
        }
        if t0 != tl {
            buf.push(sep);
            buf.push_str(&targ[t0..]);
        }
        return Ok(clean(&buf, os));
    }
    let rel = &targ[t0..];
    if os.volume_name_len(rel) > 0 {
        return Ok(format!(".{sep}{rel}"));
    }
    Ok(rel.to_owned())
}

/// `path.Base`: the last element, with trailing separators removed.
pub fn base(path: &str, os: Os) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let mut p = path.trim_end_matches(|c: char| c.is_ascii() && os.is_sep(c as u8));
    p = &p[os.volume_name_len(p)..];
    if let Some(i) = p.bytes().rposition(|b| os.is_sep(b)) {
        p = &p[i + 1..];
    }
    if p.is_empty() {
        return char::from(os.separator()).to_string();
    }
    p.to_owned()
}

/// `path.Dir`: all but the last element, cleaned.
pub fn dir(path: &str, os: Os) -> String {
    let vol = volume_name(path, os);
    let vol_len = os.volume_name_len(path);
    let b = path.as_bytes();
    let mut i = b.len();
    while i > vol_len && !os.is_sep(b[i - 1]) {
        i -= 1;
    }
    let d = clean(&path[vol_len..i], os);
    if d == "." && vol.len() > 2 {
        return vol.into_owned();
    }
    let mut out = vol.into_owned();
    out.push_str(&d);
    out
}

/// `path.IsAbs`.
pub fn is_abs(path: &str, os: Os) -> bool {
    match os {
        Os::Unix => path.starts_with('/'),
        Os::Plan9 => path.starts_with('/') || path.starts_with('#'),
        Os::Windows => {
            let l = win_volume_name_len(path.as_bytes());
            if l == 0 {
                return false;
            }
            let b = path.as_bytes();
            if is_slash(b[0]) && is_slash(b[1]) {
                return true;
            }
            b.get(l).is_some_and(|&c| is_slash(c))
        }
    }
}

/// `path.VolumeName`: the leading volume name (Windows only; empty elsewhere).
pub fn volume_name(path: &str, os: Os) -> Cow<'_, str> {
    from_slash(&path[..os.volume_name_len(path)], os)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_basics() {
        assert_eq!(clean("a//b/../c/.", Os::Unix), "a/c");
        assert_eq!(clean("", Os::Unix), ".");
        assert_eq!(clean("c:", Os::Windows), "c:.");
        assert_eq!(clean("a/../c:", Os::Windows), ".\\c:");
    }
}
