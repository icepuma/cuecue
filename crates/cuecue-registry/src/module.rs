//! Module paths, versions, import paths and cache-path escaping (Go's `mod/module` and
//! `cue/ast.ImportPath`).

use crate::error::{Error, Result};
use crate::semver;
use std::cmp::Ordering;
use std::fmt;

/// A module path with its major version (`example.com/foo@v1`) and an optional concrete version.
///
/// The version is empty for the main module.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Version {
    path: String,
    version: String,
}

impl Version {
    /// `NewVersion`: `path` may omit the major version when `version` is concrete.
    pub fn new(path: &str, version: &str) -> Result<Self> {
        let mut path = path.to_owned();
        if path == "local" {
            if !version.is_empty() {
                return Err(Error::Resolve("module 'local' cannot have version".into()));
            }
        } else if version.is_empty() || version == "none" {
            let (base, _, ok) = split_path_version(&path);
            if !ok {
                return Err(Error::Resolve(format!(
                    "path {path:?} has no major version"
                )));
            }
            if base == "local" {
                return Err(Error::Resolve("module 'local' cannot have version".into()));
            }
        } else {
            if !semver::is_valid(version) {
                return Err(Error::Resolve(format!(
                    "version {version:?} (of module {path:?}) is not well formed"
                )));
            }
            if semver::canonical(version) != version {
                return Err(Error::Resolve(format!(
                    "version {version:?} (of module {path:?}) is not canonical"
                )));
            }
            let maj = semver::major(version);
            match split_path_version(&path) {
                (_, vmaj, true) if vmaj != maj => {
                    return Err(Error::Resolve(format!(
                        "mismatched major version suffix in {path:?} (version {version})"
                    )));
                }
                (_, _, true) => {}
                _ => path = format!("{path}@{maj}"),
            }
        }
        if version.is_empty() {
            check_path(&path)?;
        } else {
            check(&path, version)?;
        }
        Ok(Version {
            path,
            version: version.to_owned(),
        })
    }

    /// `ParseVersion` requires a canonical version. It leaves path validation
    /// to the cache or registry that uses it. Use [`Self::new`] to check both.
    pub fn parse(s: &str) -> Result<Self> {
        let (base, vers, ok) = split_path_version(s);
        if !ok {
            return Err(Error::Resolve(format!("invalid module path@version {s:?}")));
        }
        if semver::canonical(vers) != vers {
            return Err(Error::Resolve(format!(
                "module version in {s:?} is not canonical"
            )));
        }
        Ok(Self::unchecked(
            format!("{base}@{}", semver::major(vers)),
            vers.to_owned(),
        ))
    }

    pub(crate) fn unchecked(path: String, version: String) -> Self {
        Version { path, version }
    }

    /// The path including the major version, e.g. `example.com/foo@v1`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The path without the major version, e.g. `example.com/foo`.
    pub fn base_path(&self) -> &str {
        split_path_version(&self.path).0
    }

    /// The concrete version, e.g. `v1.2.3`; empty for the main module.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Orders by path, then semantically by version.
    pub fn compare(&self, other: &Self) -> Ordering {
        self.path
            .cmp(&other.path)
            .then_with(|| semver::compare(&self.version, &other.version))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.version.is_empty() {
            f.write_str(&self.path)
        } else {
            write!(f, "{}@{}", self.base_path(), self.version)
        }
    }
}

/// Splits `path@version`; `ok` is false if there is no `@` or the version is empty.
pub fn split_path_version(path: &str) -> (&str, &str, bool) {
    match path.split_once('@') {
        Some((p, v)) => (p, v, !v.is_empty()),
        None => (path, "", false),
    }
}

/// An import path split into its parts: `path[@version][:qualifier]`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ImportPath {
    pub path: String,
    pub version: String,
    pub qualifier: String,
    pub explicit_qualifier: bool,
}

impl ImportPath {
    /// `ast.ParseImportPath`.
    pub fn parse(p: &str) -> Self {
        let mut parts = ImportPath::default();
        let mut without_qualifier = p;
        if let Some(i) = p.rfind(['/', ':'])
            && p.as_bytes()[i] == b':'
        {
            without_qualifier = if i == 0 { "." } else { &p[..i] };
            p[i + 1..].clone_into(&mut parts.qualifier);
            parts.explicit_qualifier = true;
        }
        without_qualifier.clone_into(&mut parts.path);
        if let (path, version, true) = split_path_version(without_qualifier) {
            version.clone_into(&mut parts.version);
            path.clone_into(&mut parts.path);
        }
        if !parts.explicit_qualifier {
            parts.qualifier = implied_qualifier(&parts.path).to_owned();
        }
        parts
    }

    /// The canonical form: the qualifier is explicit only when it differs from the implied one.
    #[must_use]
    pub fn canonical(mut self) -> Self {
        let q = implied_qualifier(&self.path);
        if q.is_empty() {
            self.explicit_qualifier = !self.qualifier.is_empty();
        } else if q == self.qualifier {
            self.explicit_qualifier = false;
        } else if self.qualifier.is_empty() && !self.explicit_qualifier {
            self.qualifier = q.to_owned();
        } else {
            self.explicit_qualifier = true;
        }
        self
    }
}

impl fmt::Display for ImportPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let need_q = self.explicit_qualifier
            || (!self.qualifier.is_empty() && implied_qualifier(&self.path) != self.qualifier);
        f.write_str(&self.path)?;
        if !self.version.is_empty() {
            write!(f, "@{}", self.version)?;
        }
        if need_q {
            write!(f, ":{}", self.qualifier)?;
        }
        Ok(())
    }
}

fn implied_qualifier(path: &str) -> &str {
    let q = path.rsplit('/').next().unwrap_or(path);
    if is_ident(q) && !q.starts_with('#') && q != "_" {
        q
    } else {
        ""
    }
}

/// Whether `s` is a valid CUE identifier (`ast.IsValidIdent`).
pub(crate) fn is_ident(s: &str) -> bool {
    let s = s.strip_prefix('#').unwrap_or(s);
    let s = s.strip_prefix("_#").unwrap_or(s);
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c == '_' || c == '$' || c.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric())
}

/// Whether an import path refers to the standard library (no dot in the first element).
pub fn is_stdlib_package(path: &str) -> bool {
    !path.split('/').next().unwrap_or("").contains('.')
}

fn invalid_path(kind: &'static str, path: &str, reason: impl Into<String>) -> Error {
    Error::InvalidPath {
        kind,
        path: path.to_owned(),
        reason: reason.into(),
    }
}

fn invalid_version(version: &str, reason: impl Into<String>) -> Error {
    Error::InvalidVersion {
        version: version.to_owned(),
        reason: reason.into(),
    }
}

/// `module.Check`: a module path with major version, plus a matching version.
pub(crate) fn check(path: &str, version: &str) -> Result<()> {
    check_path(path)?;
    if !semver::is_valid(version) {
        return Err(invalid_version(version, "not a semantic version"));
    }
    let (_, path_major, _) = split_path_version(path);
    let m = semver::major(version);
    if m != path_major {
        return Err(invalid_version(
            version,
            format!("should be {path_major}, not {m}"),
        ));
    }
    Ok(())
}

/// `module.CheckPath`: a module path, optionally with a major version.
pub fn check_path(mpath: &str) -> Result<()> {
    if mpath == "local" {
        return Ok(());
    }
    let wrap = |e: String| invalid_path("module", mpath, e);
    let base = match split_path_version(mpath) {
        (base, vers, true) => {
            if semver::major(vers) != vers {
                return Err(wrap("path can contain major version only".into()));
            }
            if vers.len() > 128 {
                return Err(wrap(format!("non-conforming version {vers:?}")));
            }
            base
        }
        _ => mpath,
    };
    check_path_without_version(base).map_err(wrap)
}

/// `module.CheckPathWithoutVersion`; the error is the bare reason.
pub fn check_path_without_version(base: &str) -> std::result::Result<(), String> {
    if split_path_version(base).2 {
        return Err("module path inappropriately contains version".into());
    }
    check_elems(base, Kind::Module)?;
    let first = base.split('/').next().unwrap_or("");
    if first.is_empty() {
        return Err("leading slash".into());
    }
    if !first.contains('.') {
        return Err("missing dot in first path element".into());
    }
    if base.starts_with('-') {
        return Err("leading dash in first path element".into());
    }
    if let Some(c) = first
        .chars()
        .find(|&c| !(c == '-' || c == '.' || c.is_ascii_digit() || c.is_ascii_lowercase()))
    {
        return Err(format!("invalid char {c:?} in first path element"));
    }
    if !is_oci_repository(base) {
        return Err("path does not conform to OCI repository name restrictions; see https://github.com/opencontainers/distribution-spec/blob/HEAD/spec.md#pulling-manifests".into());
    }
    Ok(())
}

/// `module.CheckImportPath`.
pub fn check_import_path(path: &str) -> Result<()> {
    let parts = ImportPath::parse(path);
    let wrap = |e: String| invalid_path("import", path, e);
    if parts.qualifier.contains('@') {
        return Err(wrap(
            "package qualifier must not contain a version; use path@version:qualifier syntax"
                .into(),
        ));
    }
    if semver::major(&parts.version) != parts.version {
        return Err(wrap(
            "import paths can only contain a major version specifier".into(),
        ));
    }
    check_elems(&parts.path, Kind::Import).map_err(wrap)
}

/// `module.CheckFilePath`.
pub fn check_file_path(path: &str) -> Result<()> {
    check_elems(path, Kind::File).map_err(|e| invalid_path("file", path, e))
}

/// Whether `s` matches the OCI distribution repository name grammar
/// (`[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*` components joined by `/`).
pub(crate) fn is_oci_repository(s: &str) -> bool {
    s.split('/').all(|comp| {
        let b = comp.as_bytes();
        let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
        let mut i = 0;
        loop {
            let start = i;
            while i < b.len() && alnum(b[i]) {
                i += 1;
            }
            if i == start {
                return false;
            }
            if i == b.len() {
                return true;
            }
            match b[i] {
                b'.' => i += 1,
                b'_' => i += if b.get(i + 1) == Some(&b'_') { 2 } else { 1 },
                b'-' => {
                    while i < b.len() && b[i] == b'-' {
                        i += 1;
                    }
                }
                _ => return false,
            }
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Module,
    Import,
    File,
}

const BAD_WINDOWS_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn check_elems(path: &str, kind: Kind) -> std::result::Result<(), String> {
    if path.is_empty() {
        return Err("empty string".into());
    }
    if path.starts_with('-') && kind != Kind::File {
        return Err("leading dash".into());
    }
    if path.contains("//") {
        return Err("double slash".into());
    }
    if path.ends_with('/') {
        return Err("trailing slash".into());
    }
    path.split('/').try_for_each(|e| check_elem(e, kind))
}

fn check_elem(elem: &str, kind: Kind) -> std::result::Result<(), String> {
    if elem.is_empty() {
        return Err("empty path element".into());
    }
    if elem.bytes().all(|c| c == b'.') {
        return Err(format!("invalid path element {elem:?}"));
    }
    let (first, last) = (elem.as_bytes()[0], elem.as_bytes()[elem.len() - 1]);
    if kind == Kind::Module {
        if matches!(first, b'.' | b'_' | b'-') {
            return Err(format!("leading {:?} in path element", first as char));
        }
        if matches!(last, b'.' | b'_' | b'-') {
            return Err(format!("trailing {:?} in path element", last as char));
        }
    } else if last == b'.' {
        return Err("trailing dot in path element".into());
    }
    for r in elem.chars() {
        let mod_ok = |r: char| {
            r == '-' || r == '.' || r == '_' || r.is_ascii_digit() || r.is_ascii_lowercase()
        };
        let ok = match kind {
            Kind::Module => mod_ok(r),
            Kind::Import => mod_ok(r) || r == '+' || r == '~' || r.is_ascii_uppercase(),
            Kind::File => {
                if r.is_ascii() {
                    r.is_ascii_alphanumeric() || "!#$%&()+,-.=@[]^_{}~ ".contains(r)
                } else {
                    r.is_alphabetic()
                }
            }
        };
        if !ok {
            return Err(format!("invalid char {r:?}"));
        }
    }
    let short = elem.split('.').next().unwrap_or(elem);
    if BAD_WINDOWS_NAMES
        .iter()
        .any(|b| b.eq_ignore_ascii_case(short))
    {
        return Err(format!(
            "{short:?} disallowed as path element component on Windows"
        ));
    }
    if kind != Kind::File
        && let Some(t) = short.rfind('~')
        && t < short.len() - 1
        && short[t + 1..].bytes().all(|c| c.is_ascii_digit())
    {
        return Err("trailing tilde and digits in path element".into());
    }
    Ok(())
}

/// `module.EscapePath`: upper-case letters become `!` + lower case, for case-insensitive file
/// systems. Module paths are lower case already, so this mostly validates.
pub fn escape_path(path: &str) -> Result<String> {
    check_path_without_version(path).map_err(|e| invalid_path("module", path, e))?;
    Ok(escape_string(path))
}

/// `module.EscapeVersion`.
pub fn escape_version(v: &str) -> Result<String> {
    if !semver::is_valid(v) {
        return Err(invalid_version(v, "version is not in semver syntax"));
    }
    if check_elem(v, Kind::File).is_err() || v.contains('!') {
        return Err(invalid_version(v, "disallowed version string"));
    }
    Ok(escape_string(v))
}

fn escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('!');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let v = Version::new("example.com/foo", "v1.2.3").unwrap();
        assert_eq!(v.path(), "example.com/foo@v1");
        assert_eq!(v.base_path(), "example.com/foo");
        assert_eq!(v.to_string(), "example.com/foo@v1.2.3");
        assert!(Version::new("example.com/foo@v2", "v1.2.3").is_err());
        assert!(Version::new("example.com/foo", "v1.2").is_err());
        assert!(Version::new("example.com/foo", "").is_err());
        assert_eq!(
            Version::new("example.com/foo@v0", "").unwrap().to_string(),
            "example.com/foo@v0"
        );
        assert_eq!(
            Version::parse("a.com/b@v0.1.0").unwrap().path(),
            "a.com/b@v0"
        );
        assert!(Version::parse("a.com/b@v0.1").is_err());
    }

    #[test]
    fn parse_version_checks_only_the_version() {
        let v = Version::parse("foo@v1.0.0").unwrap();
        assert_eq!(v.path(), "foo@v1");
        assert_eq!(v.to_string(), "foo@v1.0.0");
        assert!(Version::new("foo", "v1.0.0").is_err());
        for arg in ["foo", "foo@"] {
            assert_eq!(
                Version::parse(arg).unwrap_err().to_string(),
                format!("invalid module path@version {arg:?}")
            );
        }
        for arg in ["foo@v1", "foo@bad", "foo@v1.0.0+build"] {
            assert_eq!(
                Version::parse(arg).unwrap_err().to_string(),
                format!("module version in {arg:?} is not canonical")
            );
        }
    }

    #[test]
    fn replacement_paths_require_a_major_version() {
        for path in ["foo", "example.com/foo"] {
            assert_eq!(
                Version::new(path, "").unwrap_err().to_string(),
                format!("path {path:?} has no major version")
            );
        }
        assert_eq!(Version::new("local", "").unwrap().path(), "local");
        for (path, version) in [("local", "v1.0.0"), ("local@v1", "")] {
            assert_eq!(
                Version::new(path, version).unwrap_err().to_string(),
                "module 'local' cannot have version"
            );
        }
    }

    #[test]
    fn paths() {
        for ok in [
            "foo.com",
            "foo.com/bar",
            "foo.com/bar-baz__x.y",
            "github.com/a/b@v2",
        ] {
            check_path(ok).unwrap();
        }
        for bad in [
            "foo",
            "Foo.com",
            "foo.com/",
            "foo.com//bar",
            "foo.com/bar@v1.2",
            "foo.com/.bar",
            "foo.com/bar-",
            "foo.com/a._b",
            "foo.com/con",
            "foo.com/x~1",
        ] {
            assert!(check_path(bad).is_err(), "{bad}");
        }
        check_import_path("foo.com/Bar+x@v1:pkg").unwrap();
        assert!(check_import_path("foo.com/bar@v1.0.0").is_err());
        assert!(check_file_path("a/b c.cue").is_ok());
        assert!(check_file_path("a/../b").is_err());
    }

    #[test]
    fn import_paths() {
        let ip = ImportPath::parse("foo.com/bar@v1:baz");
        assert_eq!(
            (&*ip.path, &*ip.version, &*ip.qualifier),
            ("foo.com/bar", "v1", "baz")
        );
        assert_eq!(
            ImportPath::parse("foo.com/bar:bar").canonical().to_string(),
            "foo.com/bar"
        );
        assert_eq!(ImportPath::parse("foo.com/x-y").qualifier, "");
        assert_eq!(
            ImportPath::parse("foo.com/x-y:q").canonical().to_string(),
            "foo.com/x-y:q"
        );
        assert!(is_stdlib_package("list"));
        assert!(!is_stdlib_package("foo.com/x"));
    }

    #[test]
    fn escaping() {
        assert_eq!(
            escape_path("github.com/foo/bar").unwrap(),
            "github.com/foo/bar"
        );
        assert_eq!(escape_version("v1.0.0-RC").unwrap(), "v1.0.0-!r!c");
        assert!(escape_version("v1.0.0-a!b").is_err());
        assert!(escape_path("Github.com/x").is_err());
    }
}
