//! Text packages: `strings`, `regexp`, `strconv`, `path`, `html`.
//!
//! CUE v0.18.0 has no `unicode/utf8` or `path/filepath` packages; `path` takes the OS
//! (`unix`, `windows`, `plan9`) as an argument instead.

pub mod html;
pub mod path;
pub mod regexp;
pub mod strconv;
pub mod strings;
mod unicode;

pub use crate::net::idna::norm::nfc;

/// Go's `strings.EqualFold` (simple Unicode case folding).
pub fn equal_fold(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    let mut right = b.chars();
    for x in a.chars() {
        let Some(y) = right.next() else { return false };
        if x == y {
            continue;
        }
        let (small, large) = (x.min(y), x.max(y));
        let mut next = unicode::simple_fold(small);
        while small < next && next < large {
            next = unicode::simple_fold(next);
        }
        if next != large {
            return false;
        }
    }
    right.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::equal_fold;

    #[test]
    fn go_simple_case_folding() {
        for (x, y) in [
            ("Σ", "ς"),
            ("K", "\u{212a}"),
            ("ΐ", "\u{1fd3}"),
            ("ΰ", "\u{1fe3}"),
            ("ﬅ", "ﬆ"),
            ("S", "ſ"),
        ] {
            assert!(equal_fold(x, y));
            assert!(equal_fold(y, x));
        }
        for (x, y) in [
            ("İ", "i"),
            ("ı", "I"),
            ("ß", "ss"),
            ("a", "ab"),
            ("É", "éx"),
        ] {
            assert!(!equal_fold(x, y));
            assert!(!equal_fold(y, x));
        }
    }
}
