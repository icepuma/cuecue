//! Module paths, versions, import paths and cache-path escaping (Go's `mod/module` and
//! `cue/ast.ImportPath`).

use crate::error::{Error, Result};
use crate::semver;
use cuecue_syntax::literal::go_quote;
use cuecue_syntax::module_path;
pub(crate) use cuecue_syntax::module_path::is_oci_repository;
pub use cuecue_syntax::module_path::{check_path_without_version, split_path_version};
use std::cmp::Ordering;
use std::fmt;

/// A module path with its major version (`example.com/foo@v1`) and an optional concrete version.
///
/// The version is empty for the main module. The default has no path and
/// represents the invalid zero value of Go's `module.Version`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Version {
    path: String,
    version: String,
}

impl Version {
    /// `NewVersion`: `path` may omit the major version when `version` is concrete.
    pub fn new(path: &str, version: &str) -> Result<Self> {
        let path = module_path::version_path(path, version)?;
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
            return Err(Error::Resolve(format!(
                "invalid module path@version {}",
                go_quote(s)
            )));
        }
        if semver::canonical(vers) != vers {
            return Err(Error::Resolve(format!(
                "module version in {} is not canonical",
                go_quote(s)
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

    /// Whether a module path is present. Parsing alone does not validate its syntax.
    pub fn is_valid(&self) -> bool {
        !self.path.is_empty()
    }

    /// Whether this identifies a specific module version.
    pub fn is_canonical(&self) -> bool {
        self.is_valid() && !matches!(self.version.as_str(), "" | "none")
    }

    /// Whether this denotes the packages under `cue.mod/gen`, `pkg` and `usr`.
    pub fn is_local(&self) -> bool {
        self.path == "local"
    }

    /// Order by path, then semantic version, then the optional file suffix.
    pub fn compare(&self, other: &Self) -> Ordering {
        self.path.cmp(&other.path).then_with(|| {
            let (v, file) = self.version.split_once('/').unwrap_or((&self.version, ""));
            let (w, other_file) = other
                .version
                .split_once('/')
                .unwrap_or((&other.version, ""));
            semver::compare(v, w).then_with(|| file.cmp(other_file))
        })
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

/// Go's `module.Check`. Validate a path and version as supplied. The path
/// must have a matching major suffix. Version shorthands such as `v1` are valid.
/// Use [`Version::new`] to infer the suffix from a canonical version.
pub fn check(path: &str, version: &str) -> Result<()> {
    module_path::check(path, version).map_err(Error::from)
}

/// Go's `module.CheckPathMajor`. Compare the version's major component with
/// a suffix such as `v1`. Use [`check`] to validate the full path and version.
pub fn check_path_major(version: &str, path_major: &str) -> Result<()> {
    module_path::check_path_major(version, path_major).map_err(|e| invalid_version(version, e))
}

/// `module.CheckPath`: a module path, optionally with a major version.
pub fn check_path(mpath: &str) -> Result<()> {
    module_path::check_path(mpath).map_err(|e| invalid_path("module", mpath, e))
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
    module_path::check_import_elements(&parts.path).map_err(wrap)
}

/// `module.CheckFilePath`.
pub fn check_file_path(path: &str) -> Result<()> {
    module_path::check_file_path(path).map_err(|e| invalid_path("file", path, e))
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
    if module_path::check_file_path(v).is_err() || v.contains('!') {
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
    fn check_module_path_and_version() {
        for (path, version, ok) in [
            ("rsc.io/quote@v0", "0.1.0", false),
            ("rsc io/quote", "v1.0.0", false),
            ("github.com/go-yaml/yaml@v0", "v0.8.0", true),
            ("github.com/go-yaml/yaml@v1", "v1.0.0", true),
            ("github.com/go-yaml/yaml", "v2.0.0", false),
            ("github.com/go-yaml/yaml@v1", "v2.1.5", false),
            ("github.com/go-yaml/yaml@v3.0", "v3.0.0", false),
            ("github.com/go-yaml/yaml@v2", "v1.0.0", false),
            ("github.com/go-yaml/yaml@v2", "v2.0.0", true),
            ("github.com/go-yaml/yaml@v2", "v2.1.5", true),
            ("github.com/go-yaml/yaml@v2", "v3.0.0", false),
            ("rsc.io/quote", "v17.0.0", false),
            ("example.org@v1", "v1", true),
            ("example.org@v1", "v1.2", true),
            ("example.org@v1", "v1.2.3-rc.1+build", true),
        ] {
            assert_eq!(check(path, version).is_ok(), ok, "{path}, {version}");
        }
        for zeros in [126, 127] {
            let major = format!("v1{}", "0".repeat(zeros));
            let path = format!("github.com/go-yaml/yaml@{major}");
            assert_eq!(check(&path, &format!("{major}.0.0")).is_ok(), zeros == 126);
        }
    }

    #[test]
    fn version_errors_keep_the_supplied_path() {
        let path = "example.org/lib@v1";
        assert!(check_path_major("v1.2.3", "v1").is_ok());
        assert_eq!(
            check_path_major("v2.0.0", "v1").unwrap_err().to_string(),
            r#"version "v2.0.0" invalid: should be v1, not v2"#
        );
        assert_eq!(
            check(path, "v2.0.0").unwrap_err().to_string(),
            "example.org/lib@v1@v2.0.0: invalid version: should be v1, not v2"
        );
        assert_eq!(
            check("example.org/lib", "v1.2.3").unwrap_err().to_string(),
            "example.org/lib@v1.2.3: invalid version: should be , not v1"
        );
        assert!(matches!(
            check("bad", "none"),
            Err(Error::InvalidPath { .. })
        ));
        for e in [
            check(path, "none").unwrap_err(),
            Version::new(path, "none").unwrap_err(),
        ] {
            assert_eq!(
                e.to_string(),
                "example.org/lib@v1@none: invalid version: not a semantic version"
            );
            assert!(matches!(
                e,
                Error::ModuleVersion(module_path::VersionError::InvalidVersion { .. })
            ));
        }
    }

    #[test]
    fn version_identity_and_order() -> Result<()> {
        let path = "example.org/lib@v1";
        let empty = Version::default();
        assert!(!empty.is_valid());
        assert!(!empty.is_canonical());
        let local = Version::new("local", "")?;
        assert!(local.is_valid() && local.is_local());
        assert!(!local.is_canonical());
        assert_eq!(local.base_path(), "local");
        let main = Version::new(path, "")?;
        assert!(main.is_valid() && !main.is_local() && !main.is_canonical());
        let version = Version::parse("example.org/lib@v1.2.0")?;
        assert!(version.is_canonical());
        let file = |suffix: &str| Version::unchecked(path.into(), suffix.into());
        assert!(version.compare(&file("v1.2.0/a")).is_lt());
        assert!(file("v1.2.0/b").compare(&file("v1.2.0/a")).is_gt());
        assert!(file("v1.2.0/b").compare(&file("v1.10.0/a")).is_lt());
        assert!(!file("none").is_canonical());
        Ok(())
    }

    #[test]
    fn parse_errors_quote_control_characters_like_go() {
        assert_eq!(
            Version::parse("a\x01").unwrap_err().to_string(),
            r#"invalid module path@version "a\x01""#
        );
        assert_eq!(
            Version::parse("a@v1\x01").unwrap_err().to_string(),
            r#"module version in "a@v1\x01" is not canonical"#
        );
    }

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
        assert_eq!(
            check_path("foo.com/a\0b@v1").unwrap_err().to_string(),
            r#"malformed module path "foo.com/a\x00b@v1": invalid char '\x00'"#
        );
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
