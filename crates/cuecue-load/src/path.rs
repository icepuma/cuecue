//! `/`-separated path helpers and Go's `ast.ImportPath` parsing.

use crate::attr::is_ident;

pub(crate) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else if name.is_empty() {
        dir.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

pub(crate) fn parent(dir: &str) -> Option<&str> {
    if dir.is_empty() {
        None
    } else {
        Some(dir.rsplit_once('/').map_or("", |(p, _)| p))
    }
}

pub(crate) fn base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Whether `p` is `dir` or below it.
pub(crate) fn within(p: &str, dir: &str) -> bool {
    dir.is_empty() || p == dir || p.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// `p` relative to `dir` (which contains it); `""` for `dir` itself.
pub(crate) fn rel<'a>(p: &'a str, dir: &str) -> &'a str {
    if dir.is_empty() {
        p
    } else {
        p.strip_prefix(dir).map_or(p, |r| r.trim_start_matches('/'))
    }
}

/// Joins a relative path (`./x`, `../y`, `z`) to a directory, resolving `.` and `..`.
/// An absolute `p` (`/dev/stdin`) starts at the filesystem root instead.
/// `None` if it climbs above the filesystem root.
pub(crate) fn resolve(dir: &str, p: &str) -> Option<String> {
    let dir = if p.starts_with('/') { "" } else { dir };
    let mut out: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            s => out.push(s),
        }
    }
    Some(out.join("/"))
}

/// Go's `filepath.Rel(dir, p)` for clean `/`-separated paths below the same root: the
/// path from `dir` to `p`, `..` included; `"."` for `dir` itself.
pub(crate) fn rel_path(dir: &str, p: &str) -> String {
    let d: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    let t: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    let common = d.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out: Vec<&str> = vec![".."; d.len() - common];
    out.extend(&t[common..]);
    if out.is_empty() {
        ".".to_owned()
    } else {
        out.join("/")
    }
}

/// Go's `isLocalImport`: `.`, `..`, `./x`, `../x`.
pub(crate) fn is_local(p: &str) -> bool {
    p == "." || p == ".." || p.starts_with("./") || p.starts_with("../")
}

/// Go's `ast.ImportPath`: `path[@version][:qualifier]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ImportPath {
    pub(crate) path: String,
    pub(crate) version: String,
    /// Explicit, or the last path element if it is an identifier.
    pub(crate) qualifier: String,
    pub(crate) explicit: bool,
}

impl ImportPath {
    pub(crate) fn parse(s: &str) -> ImportPath {
        let mut ip = ImportPath::default();
        let mut p = s;
        let last_slash = p.rfind('/').map_or(0, |i| i + 1);
        if let Some(i) = p[last_slash..].rfind(':') {
            let i = last_slash + i;
            p[i + 1..].clone_into(&mut ip.qualifier);
            ip.explicit = true;
            p = &p[..i];
        }
        if let (path, version, true) = cuecue_syntax::module_path::split_path_version(p) {
            version.clone_into(&mut ip.version);
            p = path;
        }
        p.clone_into(&mut ip.path);
        if !ip.explicit {
            let last = base(&ip.path);
            if is_ident(last) && !last.starts_with('#') {
                ip.qualifier = last.to_owned();
            }
        }
        ip
    }

    /// Go's cutModulePrefix accepts the module root or a subpackage with
    /// a compatible major version.
    pub(crate) fn in_module(&self, module: &str) -> bool {
        let (base, version, _) = cuecue_syntax::module_path::split_path_version(module);
        !base.is_empty()
            && within(&self.path, base)
            && (self.path == base
                || self.version.is_empty()
                || version.is_empty()
                || self.version == version)
    }

    /// `path[@version]`.
    pub(crate) fn unqualified(&self) -> String {
        if self.version.is_empty() {
            self.path.clone()
        } else {
            format!("{}@{}", self.path, self.version)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_paths() {
        let ip = ImportPath::parse("foo.com/bar@v1:baz");
        assert_eq!(
            (ip.path.as_str(), ip.version.as_str()),
            ("foo.com/bar", "v1")
        );
        assert_eq!((ip.qualifier.as_str(), ip.explicit), ("baz", true));
        assert_eq!(ImportPath::parse("mod.com/x").qualifier, "x");
        assert_eq!(ImportPath::parse("mod.com/1x").qualifier, "");
        assert_eq!(ImportPath::parse(".:p").path, ".");
        assert_eq!(resolve("a/b", "../c").as_deref(), Some("a/c"));
        assert_eq!(resolve("", ".."), None);
        assert_eq!(resolve("a/b", "/dev/stdin").as_deref(), Some("dev/stdin"));
        assert!(within("a/b", "a") && !within("ab", "a"));
    }
}
