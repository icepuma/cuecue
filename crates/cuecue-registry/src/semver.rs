//! Semantic versions with a leading `v`, a port of `golang.org/x/mod/semver` (which Go `cue`
//! vendors as `internal/mod/semver`). Shorthands `v1` and `v1.2` are valid and mean `v1.0.0` and
//! `v1.2.0`.

use std::cmp::Ordering;

#[derive(Default)]
struct Parsed<'a> {
    major: &'a str,
    minor: &'a str,
    patch: &'a str,
    short: &'static str,
    prerelease: &'a str,
    build: &'a str,
}

fn parse(v: &str) -> Option<Parsed<'_>> {
    let mut p = Parsed::default();
    let rest = v.strip_prefix('v')?;
    let (major, rest) = parse_int(rest)?;
    p.major = major;
    if rest.is_empty() {
        p.minor = "0";
        p.patch = "0";
        p.short = ".0.0";
        return Some(p);
    }
    let (minor, rest) = parse_int(rest.strip_prefix('.')?)?;
    p.minor = minor;
    if rest.is_empty() {
        p.patch = "0";
        p.short = ".0";
        return Some(p);
    }
    let (patch, mut rest) = parse_int(rest.strip_prefix('.')?)?;
    p.patch = patch;
    if rest.starts_with('-') {
        let (pre, r) = parse_ident_list(rest, true)?;
        p.prerelease = pre;
        rest = r;
    }
    if rest.starts_with('+') {
        let (build, r) = parse_ident_list(rest, false)?;
        p.build = build;
        rest = r;
    }
    rest.is_empty().then_some(p)
}

fn parse_int(v: &str) -> Option<(&str, &str)> {
    let n = v.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 || (v.as_bytes()[0] == b'0' && n != 1) {
        return None;
    }
    Some(v.split_at(n))
}

/// Parses `-a.b` (prerelease, numeric identifiers without leading zeros) or `+a.b` (build).
fn parse_ident_list(v: &str, prerelease: bool) -> Option<(&str, &str)> {
    let b = v.as_bytes();
    let (mut i, mut start) = (1, 1);
    while i < b.len() && (!prerelease || b[i] != b'+') {
        let c = b[i];
        if !c.is_ascii_alphanumeric() && c != b'-' && c != b'.' {
            return None;
        }
        if c == b'.' {
            if start == i || (prerelease && is_bad_num(&v[start..i])) {
                return None;
            }
            start = i + 1;
        }
        i += 1;
    }
    if start == i || (prerelease && is_bad_num(&v[start..i])) {
        return None;
    }
    Some(v.split_at(i))
}

fn is_num(v: &str) -> bool {
    !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit())
}

fn is_bad_num(v: &str) -> bool {
    is_num(v) && v.len() > 1 && v.starts_with('0')
}

/// Whether `v` is a valid semantic version.
pub fn is_valid(v: &str) -> bool {
    parse(v).is_some()
}

/// The canonical form of `v` (`v1` → `v1.0.0`, build suffix dropped), or `""` if invalid.
pub fn canonical(v: &str) -> String {
    match parse(v) {
        None => String::new(),
        Some(p) if !p.build.is_empty() => v[..v.len() - p.build.len()].to_owned(),
        Some(p) => format!("{v}{}", p.short),
    }
}

/// The major version prefix, e.g. `v2` for `v2.1.0`, or `""` if invalid.
pub fn major(v: &str) -> &str {
    parse(v).map_or("", |p| &v[..=p.major.len()])
}

/// The prerelease suffix including the `-`, or `""`.
pub fn prerelease(v: &str) -> &str {
    parse(v).map_or("", |p| p.prerelease)
}

/// The build suffix including the `+`, or `""`.
pub fn build(v: &str) -> &str {
    parse(v).map_or("", |p| p.build)
}

/// Compares two versions; an invalid version is less than any valid one and equal to other
/// invalid ones.
pub fn compare(v: &str, w: &str) -> Ordering {
    match (parse(v), parse(w)) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(a), Some(b)) => cmp_int(a.major, b.major)
            .then_with(|| cmp_int(a.minor, b.minor))
            .then_with(|| cmp_int(a.patch, b.patch))
            .then_with(|| cmp_prerelease(a.prerelease, b.prerelease)),
    }
}

/// Sorts versions by [`compare`], ties broken by string order.
pub fn sort(list: &mut [String]) {
    list.sort_by(|a, b| compare(a, b).then_with(|| a.cmp(b)));
}

fn cmp_int(x: &str, y: &str) -> Ordering {
    x.len().cmp(&y.len()).then_with(|| x.cmp(y))
}

fn cmp_prerelease(x: &str, y: &str) -> Ordering {
    if x == y {
        return Ordering::Equal;
    }
    if x.is_empty() {
        return Ordering::Greater;
    }
    if y.is_empty() {
        return Ordering::Less;
    }
    let mut xs = x[1..].split('.');
    let mut ys = y[1..].split('.');
    loop {
        match (xs.next(), ys.next()) {
            (Some(dx), Some(dy)) if dx != dy => {
                return match (is_num(dx), is_num(dy)) {
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (true, true) => cmp_int(dx, dy),
                    (false, false) => dx.cmp(dy),
                };
            }
            (Some(_), Some(_)) => {}
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return Ordering::Equal,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn validity_and_canonical() {
        for (v, canon) in [
            ("v1", "v1.0.0"),
            ("v1.2", "v1.2.0"),
            ("v1.2.3-pre+meta", "v1.2.3-pre"),
            ("v0.0.0-20210101-abc", "v0.0.0-20210101-abc"),
            ("1.2.3", ""),
            ("v1.2.3-01", ""),
            ("v01.2.3", ""),
            ("v1-pre", ""),
            ("v1.2.3-", ""),
            ("v1.2.3+", ""),
            ("v1.2.3+a..b", ""),
        ] {
            assert_eq!(canonical(v), canon, "{v}");
            assert_eq!(is_valid(v), !canon.is_empty(), "{v}");
        }
        assert_eq!(major("v2.3.4"), "v2");
        assert_eq!(major("x"), "");
        assert_eq!(prerelease("v1.0.0-rc.1+b"), "-rc.1");
        assert_eq!(build("v1.0.0-rc.1+b"), "+b");
    }

    #[test]
    fn ordering() {
        // From semver.org §11.
        let order = [
            "v1.0.0-alpha",
            "v1.0.0-alpha.1",
            "v1.0.0-alpha.beta",
            "v1.0.0-beta",
            "v1.0.0-beta.2",
            "v1.0.0-beta.11",
            "v1.0.0-rc.1",
            "v1.0.0",
            "v1.2.0",
            "v1.10.0",
            "v2",
        ];
        for w in order.windows(2) {
            assert_eq!(compare(w[0], w[1]), Ordering::Less, "{w:?}");
            assert_eq!(compare(w[1], w[0]), Ordering::Greater, "{w:?}");
        }
        assert_eq!(compare("v1", "v1.0.0"), Ordering::Equal);
        assert_eq!(compare("bad", "v0.0.1"), Ordering::Less);
        let mut l: Vec<String> = ["v1.0.0", "v1", "v0.1.0"].map(String::from).into();
        sort(&mut l);
        assert_eq!(l, ["v0.1.0", "v1", "v1.0.0"]);
    }
}
