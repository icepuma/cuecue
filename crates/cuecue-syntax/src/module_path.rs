//! CUE module paths and the path rules shared with imports and module files.

use crate::literal::{go_quote, go_quote_rune};
use crate::semver;

/// Splits `path@version`; `ok` is false if there is no `@` or the version is empty.
pub fn split_path_version(path: &str) -> (&str, &str, bool) {
    match path.split_once('@') {
        Some((p, v)) => (p, v, !v.is_empty()),
        None => (path, "", false),
    }
}

/// Read the module field as in Go's `modfiledata.File.init`. A path without
/// a suffix defaults to v0. Explicit versions are checked before dependencies.
pub fn split_main_path(module: &str) -> Result<(&str, &str), String> {
    match split_path_version(module) {
        (path, major, true) => {
            if semver::major(major) != major {
                return Err(format!(
                    "module path {module} should contain the major version only"
                ));
            }
            Ok((path, major))
        }
        ("", _, _) => Err("empty module path".into()),
        (path, _, _) => {
            check_path_without_version(path)
                .map_err(|e| format!("module path {} is not valid: {e}", go_quote(path)))?;
            Ok((path, "v0"))
        }
    }
}

/// Check the qualified main module after language and dependency validation.
/// This second step gives explicit and implicit major versions distinct errors.
pub fn check_main_version(path: &str, major: &str) -> Result<(), String> {
    if path == "local" {
        return Err("module 'local' cannot have version".into());
    }
    let qualified = format!("{path}@{major}");
    check_path(&qualified)
        .map_err(|e| format!("malformed module path {}: {e}", go_quote(&qualified)))
}

/// Keep path and version failures distinct for the registry's typed errors.
#[derive(Debug)]
pub enum VersionError {
    Resolve(String),
    Path {
        path: String,
        reason: String,
    },
    InvalidVersion {
        path: String,
        version: String,
        reason: String,
    },
}

impl std::error::Error for VersionError {}

impl std::fmt::Display for VersionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Resolve(message) => f.write_str(message),
            Self::Path { path, reason } => {
                write!(f, "malformed module path {}: {reason}", go_quote(path))
            }
            Self::InvalidVersion {
                path,
                version,
                reason,
            } => write!(f, "{path}@{version}: invalid version: {reason}"),
        }
    }
}

/// Go's `module.CheckPathMajor`. Only compare the major components here.
/// The caller checks the syntax of the complete version.
pub fn check_path_major(version: &str, path_major: &str) -> Result<(), String> {
    let major = semver::major(version);
    if major != path_major {
        return Err(format!("should be {path_major}, not {major}"));
    }
    Ok(())
}

/// Go's `module.Check`. Check the supplied path and version without adding
/// a major suffix or requiring a canonical version.
pub fn check(path: &str, version: &str) -> Result<(), VersionError> {
    check_path(path).map_err(|reason| VersionError::Path {
        path: path.to_owned(),
        reason,
    })?;
    let invalid = |reason| VersionError::InvalidVersion {
        path: path.to_owned(),
        version: version.to_owned(),
        reason,
    };
    if !semver::is_valid(version) {
        return Err(invalid("not a semantic version".into()));
    }
    check_path_major(version, split_path_version(path).1).map_err(invalid)
}

/// Go's `module.NewVersion`. Infer the major suffix from a concrete version,
/// or require an explicit suffix when the caller provides only the path.
pub fn version_path(path: &str, version: &str) -> Result<String, VersionError> {
    use VersionError::Resolve;
    let (base, suffix, qualified) = split_path_version(path);
    let mut full = path.to_owned();
    if path == "local" {
        if !version.is_empty() {
            return Err(Resolve("module 'local' cannot have version".into()));
        }
    } else if version.is_empty() || version == "none" {
        if !qualified {
            return Err(Resolve(format!(
                "path {} has no major version",
                go_quote(path)
            )));
        }
        if base == "local" {
            return Err(Resolve("module 'local' cannot have version".into()));
        }
    } else {
        if !semver::is_valid(version) {
            return Err(Resolve(format!(
                "version {} (of module {}) is not well formed",
                go_quote(version),
                go_quote(path)
            )));
        }
        if semver::canonical(version) != version {
            return Err(Resolve(format!(
                "version {} (of module {}) is not canonical",
                go_quote(version),
                go_quote(path)
            )));
        }
        let major = semver::major(version);
        if qualified && suffix != major {
            return Err(Resolve(format!(
                "mismatched major version suffix in {} (version {version})",
                go_quote(path)
            )));
        }
        if !qualified {
            full.push('@');
            full.push_str(major);
        }
    }
    if version.is_empty() {
        if let Err(reason) = check_path(&full) {
            return Err(VersionError::Path { path: full, reason });
        }
    } else {
        check(&full, version)?;
    }
    Ok(full)
}

/// Check one dependency after schema validation. Seed `defaults` with the
/// main module's base path, which already has a default major version.
pub fn check_dependency(
    path: &str,
    version: &str,
    default: bool,
    strict: bool,
    defaults: &mut std::collections::BTreeSet<String>,
) -> Result<(), String> {
    let full = version_path(path, version).map_err(|e| {
        format!(
            "cannot make version from module {}, version {}: {e}",
            go_quote(path),
            go_quote(version)
        )
    })?;
    if strict && full != path {
        return Err(format!("no major version in {}", go_quote(path)));
    }
    let base = split_path_version(&full).0;
    if default && !defaults.insert(base.to_owned()) {
        return Err(format!("multiple default major versions found for {base}"));
    }
    Ok(())
}

/// `module.CheckPath`: a module path, optionally with a major version.
pub fn check_path(mpath: &str) -> Result<(), String> {
    if mpath == "local" {
        return Ok(());
    }
    let base = match split_path_version(mpath) {
        (base, vers, true) => {
            if semver::major(vers) != vers {
                return Err("path can contain major version only".into());
            }
            if vers.len() > 128 {
                return Err(format!("non-conforming version {vers:?}"));
            }
            base
        }
        _ => mpath,
    };
    check_path_without_version(base)
}

/// `module.CheckPathWithoutVersion`; the error is the bare reason.
pub fn check_path_without_version(base: &str) -> Result<(), String> {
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
        return Err(format!(
            "invalid char {} in first path element",
            go_quote_rune(c)
        ));
    }
    if !is_oci_repository(base) {
        return Err("path does not conform to OCI repository name restrictions; see https://github.com/opencontainers/distribution-spec/blob/HEAD/spec.md#pulling-manifests".into());
    }
    Ok(())
}

/// Check the path component of an import after removing its version and qualifier.
pub fn check_import_elements(path: &str) -> Result<(), String> {
    check_elems(path, Kind::Import)
}

/// Check a file path relative to the module root.
pub fn check_file_path(path: &str) -> Result<(), String> {
    check_elems(path, Kind::File)
}

/// Whether `s` matches the OCI distribution repository name grammar
/// (`[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*` components joined by `/`).
pub fn is_oci_repository(s: &str) -> bool {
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

fn check_elems(path: &str, kind: Kind) -> Result<(), String> {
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

fn check_elem(elem: &str, kind: Kind) -> Result<(), String> {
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
            return Err(format!("invalid char {}", go_quote_rune(r)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_elements() {
        for (path, reason) in [
            ("/foo.com", "empty path element"),
            ("foo.com/", "trailing slash"),
            ("foo.com//bar", "double slash"),
            ("foo.com/../bar", r#"invalid path element "..""#),
            ("foo.com/.bar", "leading '.' in path element"),
            ("foo.com/x-", "trailing '-' in path element"),
            ("foo_bar.com", "invalid char '_' in first path element"),
            ("foo.com/é", "invalid char 'é'"),
            (
                "foo.com/aux.txt",
                r#""aux" disallowed as path element component on Windows"#,
            ),
        ] {
            assert_eq!(
                check_path_without_version(path),
                Err(reason.to_owned()),
                "{path}"
            );
        }
        assert!(is_oci_repository("example.org/a__b--c.d"));
        assert!(!is_oci_repository("example.org/a___b"));
        assert!(!is_oci_repository("example..org/a"));
    }

    #[test]
    fn invalid_characters_use_go_quoting() {
        for (c, escaped, rune) in [
            ('\0', r"\x00", r"'\x00'"),
            ('\x07', r"\a", r"'\a'"),
            ('\x7f', r"\x7f", r"'\x7f'"),
            ('\u{a0}', r"\u00a0", r"'\u00a0'"),
            ('\u{e0001}', r"\U000e0001", r"'\U000e0001'"),
            ('\'', "'", r"'\''"),
            ('"', r#"\""#, r#"'"'"#),
            ('\\', r"\\", r"'\\'"),
        ] {
            let path = format!("example.org/a{c}");
            assert_eq!(
                split_main_path(&path),
                Err(format!(
                    r#"module path "example.org/a{escaped}" is not valid: invalid char {rune}"#
                ))
            );
            assert_eq!(
                check_main_version(&path, "v1"),
                Err(format!(
                    r#"malformed module path "example.org/a{escaped}@v1": invalid char {rune}"#
                ))
            );
        }
    }

    #[test]
    fn major_version_tag_limit() {
        let major = format!("v{}", "1".repeat(127));
        assert_eq!(check_path(&format!("example.org@{major}")), Ok(()));
        assert_eq!(
            check_path(&format!("example.org@{major}1")),
            Err(format!(r#"non-conforming version "{major}1""#))
        );
    }
}
