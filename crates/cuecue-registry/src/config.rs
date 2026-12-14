//! Registry configuration: `$CUE_REGISTRY` (Go's `internal/mod/modresolve` and
//! `mod/modconfig`), environment and the user cache/config directories.

use crate::error::{Error, Result};
use crate::modfile::{Lit, read_data_file};
use crate::module;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

/// The registry used when `$CUE_REGISTRY` names no catch-all registry.
pub const DEFAULT_REGISTRY: &str = "registry.cue.works";

/// Environment lookups. `Env::process()` reads the process environment; `Env::from_vars` uses
/// only the given variables, which keeps tests and embedders hermetic.
#[derive(Clone, Debug, Default)]
pub struct Env(Option<BTreeMap<String, String>>);

impl Env {
    pub fn process() -> Self {
        Env(None)
    }

    pub fn from_vars<K: Into<String>, V: Into<String>>(
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Env(Some(
            vars.into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        ))
    }

    /// The value of `key`, treating empty as unset.
    pub fn get(&self, key: &str) -> Option<String> {
        let v = match &self.0 {
            Some(m) => m.get(key).cloned(),
            None => std::env::var(key).ok(),
        };
        v.filter(|v| !v.is_empty())
    }

    fn home(&self) -> Option<PathBuf> {
        self.get(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
    }

    /// `$CUE_CACHE_DIR`, else Go's `os.UserCacheDir()/cue`.
    pub fn cache_dir(&self) -> Result<PathBuf> {
        if let Some(d) = self.get("CUE_CACHE_DIR") {
            return Ok(d.into());
        }
        self.user_dir("LocalAppData", "Library/Caches", "XDG_CACHE_HOME", ".cache")
            .map(|b| b.join("cue"))
            .map_err(|e| {
                Error::Config(format!(
                    "cannot determine system cache directory (consider setting $CUE_CACHE_DIR): {e}"
                ))
            })
    }

    /// `$CUE_CONFIG_DIR`, else Go's `os.UserConfigDir()/cue`.
    pub fn config_dir(&self) -> Result<PathBuf> {
        if let Some(d) = self.get("CUE_CONFIG_DIR") {
            return Ok(d.into());
        }
        self.user_dir(
            "AppData",
            "Library/Application Support",
            "XDG_CONFIG_HOME",
            ".config",
        )
        .map(|b| b.join("cue"))
        .map_err(|e| {
            Error::Config(format!(
                "cannot determine system config directory (consider setting $CUE_CONFIG_DIR): {e}"
            ))
        })
    }

    /// Go's `os.UserCacheDir` and `os.UserConfigDir`, with their errors.
    fn user_dir(
        &self,
        windows: &str,
        macos: &str,
        xdg: &str,
        unix: &str,
    ) -> std::result::Result<PathBuf, String> {
        if cfg!(windows) {
            return self
                .get(windows)
                .map(PathBuf::from)
                .ok_or_else(|| format!("%{windows}% is not defined"));
        }
        if cfg!(target_os = "macos") {
            return self
                .home()
                .map(|h| h.join(macos))
                .ok_or_else(|| "$HOME is not defined".to_owned());
        }
        match self.get(xdg).map(PathBuf::from) {
            Some(d) if d.is_absolute() => Ok(d),
            Some(_) => Err(format!("path in ${xdg} is relative")),
            None => self
                .home()
                .map(|h| h.join(unix))
                .ok_or_else(|| format!("neither ${xdg} nor $HOME are defined")),
        }
    }
}

/// Where a module lives: registry host, repository and tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    /// `host` or `host:port`.
    pub host: String,
    /// Use plain HTTP.
    pub insecure: bool,
    pub repository: String,
    /// The tag for the version; for an empty version, the prefix all version tags share.
    pub tag: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathEncoding {
    Path,
    HashAsRepo,
    HashAsTag,
}

#[derive(Clone, Debug)]
struct RegistryConfig {
    none: bool,
    host: String,
    repository: String,
    insecure: bool,
    encoding: PathEncoding,
    prefix_for_tags: String,
    strip_prefix: bool,
}

/// Maps module paths to registry locations, from `$CUE_REGISTRY`.
#[derive(Clone, Debug)]
pub struct Resolver {
    /// Prefix → registry; the empty prefix is the catch-all.
    registries: Vec<(String, RegistryConfig)>,
}

impl Resolver {
    /// Interprets a `$CUE_REGISTRY` value (`""` means the default): `file:PATH` and `inline:CUE`
    /// name a config file, `simple:` and bare values are `prefix=registry,...` lists.
    pub fn from_cue_registry(value: &str) -> Result<Self> {
        let bad = |e: String| Error::Config(format!("bad value for registry: {e}"));
        let (kind, rest) = value.split_once(':').unwrap_or((value, ""));
        match kind {
            "file" => {
                let data = std::fs::read(rest).map_err(|e| Error::io(rest, e))?;
                Self::parse_config(&String::from_utf8_lossy(&data), DEFAULT_REGISTRY).map_err(bad)
            }
            "inline" => Self::parse_config(rest, DEFAULT_REGISTRY).map_err(bad),
            "simple" => Self::parse_simple(rest, DEFAULT_REGISTRY).map_err(bad),
            _ => Self::parse_simple(value, DEFAULT_REGISTRY).map_err(bad),
        }
    }

    /// `ParseCUERegistry`.
    fn parse_simple(s: &str, catch_all_default: &str) -> Result<Self, String> {
        let s = if s.is_empty() { catch_all_default } else { s };
        let mut regs: Vec<(String, RegistryConfig)> = Vec::new();
        for part in s.split(',') {
            let (key, val) = match part.split_once('=') {
                None if part.is_empty() => return Err("empty registry part".into()),
                None if regs.iter().any(|(k, _)| k.is_empty()) => {
                    return Err("duplicate catch-all registry".into());
                }
                None => ("", part),
                Some(("", _)) => return Err("empty module prefix".into()),
                Some((_, "")) => return Err("empty registry reference".into()),
                Some((k, v)) => {
                    module::check_path_without_version(k)
                        .map_err(|e| format!("invalid module path {k:?}: {e}"))?;
                    if regs.iter().any(|(k2, _)| k2 == k) {
                        return Err(format!("duplicate module prefix {k:?}"));
                    }
                    (k, v)
                }
            };
            let reg = parse_registry(val).map_err(|e| format!("invalid registry {val:?}: {e}"))?;
            regs.push((key.to_owned(), reg));
        }
        if !regs.iter().any(|(k, _)| k.is_empty()) {
            let reg = parse_registry(catch_all_default)
                .map_err(|e| format!("invalid catch-all registry {catch_all_default:?}: {e}"))?;
            regs.push((String::new(), reg));
        }
        Self::new(regs)
    }

    /// `ParseConfig`: the CUE registry configuration file (`moduleRegistries`,
    /// `defaultRegistry`).
    fn parse_config(src: &str, catch_all_default: &str) -> Result<Self, String> {
        let v =
            read_data_file(src).map_err(|e| format!("invalid registry configuration file: {e}"))?;
        let Lit::Struct(fields) = v else {
            return Err("invalid configuration file".into());
        };
        let mut regs = Vec::new();
        for (k, v) in &fields {
            match (k.as_str(), v) {
                ("moduleRegistries", Lit::Struct(m)) => {
                    for (prefix, r) in m {
                        module::check_path_without_version(prefix)
                            .map_err(|e| format!("invalid module path {prefix:?}: {e}"))?;
                        let reg = config_registry(r).map_err(|e| {
                            format!("invalid registry configuration in {prefix:?}: {e}")
                        })?;
                        regs.push((prefix.clone(), reg));
                    }
                }
                ("defaultRegistry", r) => {
                    let reg = config_registry(r)
                        .map_err(|e| format!("invalid default registry configuration: {e}"))?;
                    regs.push((String::new(), reg));
                }
                _ => {
                    return Err(format!(
                        "invalid configuration file: {k}: field not allowed"
                    ));
                }
            }
        }
        if !regs.iter().any(|(k, _)| k.is_empty()) {
            let reg = parse_registry(catch_all_default)
                .map_err(|e| format!("invalid catch-all registry {catch_all_default:?}: {e}"))?;
            regs.push((String::new(), reg));
        }
        Self::new(regs)
    }

    fn new(registries: Vec<(String, RegistryConfig)>) -> Result<Self, String> {
        let mut hosts: BTreeMap<&str, bool> = BTreeMap::new();
        for (_, r) in registries.iter().filter(|(_, r)| !r.none) {
            if *hosts.entry(&r.host).or_insert(r.insecure) != r.insecure {
                return Err(format!(
                    "registry host {:?} is specified both as secure and insecure",
                    r.host
                ));
            }
        }
        Ok(Resolver { registries })
    }

    /// All registry hosts (name, insecure), sorted by name.
    pub fn all_hosts(&self) -> Vec<(String, bool)> {
        let mut h: Vec<_> = self
            .registries
            .iter()
            .filter(|(_, r)| !r.none)
            .map(|(_, r)| (r.host.clone(), r.insecure))
            .collect();
        h.sort();
        h.dedup();
        h
    }

    /// Validate the final OCI reference before the client uses it in a request.
    /// The lexical resolver also serves `cue mod resolve` and tag enumeration.
    pub(crate) fn resolve_module(&self, mv: &module::Version) -> Result<Option<Location>> {
        let Some(loc) = self.resolve(mv.base_path(), mv.version()) else {
            return Ok(None);
        };
        if loc.tag.is_empty() {
            return Err(Error::Resolve(format!(
                "module {mv} unexpectedly resolved to empty tag"
            )));
        }
        let reason = if !module::is_oci_repository(&loc.repository) {
            "name invalid: invalid repository name"
        } else if !is_valid_tag(&loc.tag) {
            // Go's ocirequest.Parse returns errNotFound for a manifest
            // reference that is neither a tag nor a digest.
            "404 Not Found: page not found"
        } else {
            return Ok(Some(loc));
        };
        Err(Error::Resolve(format!(
            "module {mv} in registry {:?}: invalid OCI request: {reason}",
            loc.host
        )))
    }

    /// `ResolveToLocation`: the location of `module_path` (no major version) at `version`;
    /// `None` if the module routes to `none`.
    pub fn resolve(&self, module_path: &str, version: &str) -> Option<Location> {
        if module_path.is_empty() {
            return None;
        }
        let mut best: Option<&(String, RegistryConfig)> = None;
        for entry in &self.registries {
            let pat = entry.0.as_str();
            let matches = pat.is_empty()
                || pat == module_path
                || (module_path.starts_with(pat)
                    && module_path.as_bytes().get(pat.len()) == Some(&b'/'));
            if matches && best.is_none_or(|b| b.0.len() < pat.len()) {
                best = Some(entry);
            }
        }
        let (prefix, reg) = best?;
        if reg.none {
            return None;
        }
        let hash = || {
            Sha256::digest(module_path.as_bytes())
                .iter()
                .fold(String::new(), |mut s, b| {
                    let _ = write!(s, "{b:02x}");
                    s
                })
        };
        let join = |a: &str, b: &str| match (a.is_empty(), b.is_empty()) {
            (true, _) => b.to_owned(),
            (_, true) => a.to_owned(),
            _ => format!("{a}/{b}"),
        };
        let (repository, tag) = match reg.encoding {
            PathEncoding::Path => {
                let mut mpath = module_path;
                if reg.strip_prefix {
                    mpath = mpath.strip_prefix(prefix.as_str()).unwrap_or(mpath);
                    mpath = mpath.strip_prefix('/').unwrap_or(mpath);
                }
                (
                    join(&reg.repository, mpath),
                    format!("{}{version}", reg.prefix_for_tags),
                )
            }
            PathEncoding::HashAsRepo => (
                format!("{}/{}", reg.repository, hash()),
                format!("{}{version}", reg.prefix_for_tags),
            ),
            PathEncoding::HashAsTag => (
                reg.repository.clone(),
                format!("{}{}-{version}", reg.prefix_for_tags, hash()),
            ),
        };
        Some(Location {
            host: reg.host.clone(),
            insecure: reg.insecure,
            repository,
            tag,
        })
    }
}

fn config_registry(v: &Lit) -> Result<RegistryConfig, String> {
    let Lit::Struct(fields) = v else {
        return Err("registry entry must be a struct".into());
    };
    let mut registry = None;
    let mut encoding = PathEncoding::Path;
    let mut prefix_for_tags = String::new();
    let mut strip_prefix = false;
    for (k, v) in fields {
        match (k.as_str(), v) {
            ("registry", Lit::String(s)) => registry = Some(s.as_str()),
            ("pathEncoding", Lit::String(s)) => {
                encoding = match s.as_str() {
                    "path" => PathEncoding::Path,
                    "hashAsRepo" => PathEncoding::HashAsRepo,
                    "hashAsTag" => PathEncoding::HashAsTag,
                    _ => return Err(format!("pathEncoding: invalid value {s:?}")),
                }
            }
            ("prefixForTags", Lit::String(s)) => prefix_for_tags.clone_from(s),
            ("stripPrefix", Lit::Bool(b)) => strip_prefix = *b,
            _ => return Err(format!("{k}: field not allowed or invalid")),
        }
    }
    let mut reg = parse_registry(registry.ok_or("registry: field is required but not present")?)?;
    if !prefix_for_tags.is_empty() && !is_valid_tag(&prefix_for_tags) {
        return Err(format!("invalid tag prefix {prefix_for_tags:?}"));
    }
    if strip_prefix {
        if encoding != PathEncoding::Path {
            return Err("cannot strip prefix unless using path encoding".into());
        }
        if reg.repository.is_empty() {
            return Err(
                "use of stripPrefix requires a non-empty repository within the registry".into(),
            );
        }
    }
    reg.encoding = encoding;
    reg.prefix_for_tags = prefix_for_tags;
    reg.strip_prefix = strip_prefix;
    Ok(reg)
}

/// `[\w][\w.-]{0,127}`.
fn is_valid_tag(t: &str) -> bool {
    let w = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let b = t.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && w(b[0])
        && b[1..].iter().all(|&c| w(c) || c == b'.' || c == b'-')
}

/// Parses `host[:port][/repo][+secure|+insecure]` or `none`.
fn parse_registry(env0: &str) -> Result<RegistryConfig, String> {
    let mut reg = RegistryConfig {
        none: false,
        host: String::new(),
        repository: String::new(),
        insecure: false,
        encoding: PathEncoding::Path,
        prefix_for_tags: String::new(),
        strip_prefix: false,
    };
    if env0 == "none" {
        reg.none = true;
        return Ok(reg);
    }
    let (env, suffix) = match env0.rfind('+') {
        Some(i) if i > 0 => (&env0[..i], &env0[i..]),
        _ => (env0, ""),
    };
    let (host, repo) = env.split_once('/').unwrap_or((env, ""));
    if !is_valid_host(host) {
        return Err(format!("invalid host name {host:?} in registry"));
    }
    if env.contains('/') {
        if repo.contains(':') || repo.contains('@') {
            return Err("cannot have an associated tag or digest".into());
        }
        if !module::is_oci_repository(repo) {
            return Err(format!("invalid reference syntax ({env:?})"));
        }
    }
    reg.insecure = match suffix {
        "" => is_insecure_host(host),
        "+insecure" => true,
        "+secure" => false,
        _ => {
            return Err(format!(
                "unknown suffix ({suffix:?}), need +insecure, +secure or no suffix)"
            ));
        }
    };
    host.clone_into(&mut reg.host);
    repo.clone_into(&mut reg.repository);
    Ok(reg)
}

/// `ociref.IsValidHost`: a domain (labels of alphanumerics and dashes, dot separated) or a
/// bracketed IPv6 address, with an optional port.
fn is_valid_host(h: &str) -> bool {
    let (name, port) = if let Some(rest) = h.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ip6, port)) if ip6.parse::<std::net::Ipv6Addr>().is_ok() => ("x", port),
            _ => return false,
        }
    } else {
        match h.rsplit_once(':') {
            Some((n, _)) => (n, &h[n.len()..]),
            None => (h, ""),
        }
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()));
    let label_ok = |l: &str| {
        let b = l.as_bytes();
        !b.is_empty()
            && b[0].is_ascii_alphanumeric()
            && b[b.len() - 1].is_ascii_alphanumeric()
            && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
    };
    port_ok && name.split('.').all(label_ok)
}

/// localhost, 127.0.0.1 and `::1` default to plain HTTP.
fn is_insecure_host(host_port: &str) -> bool {
    let host = match host_port.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|c| c.is_ascii_digit()) && !h.ends_with(':') => h,
        _ => host_port,
    };
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|a| a == std::net::Ipv4Addr::LOCALHOST || a == std::net::Ipv6Addr::LOCALHOST)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    fn loc(r: &Resolver, m: &str, v: &str) -> Option<(String, bool, String, String)> {
        r.resolve(m, v)
            .map(|l| (l.host, l.insecure, l.repository, l.tag))
    }

    #[test]
    fn resolved_module_checks_oci_repository_and_tag() {
        let r = Resolver::from_cue_registry("registry.example").unwrap();
        let mv = module::Version::parse("foo@v1.0.0").unwrap();
        let loc = r.resolve_module(&mv).unwrap().unwrap();
        assert_eq!(loc.repository, "foo");
        assert_eq!(loc.tag, "v1.0.0");
        let bad = module::Version::parse("example.com/../foo@v1.0.0").unwrap();
        assert!(
            r.resolve_module(&bad)
                .unwrap_err()
                .to_string()
                .contains("invalid repository name")
        );
        let long = module::Version::parse(&format!("foo@v1.0.0-{}", "x".repeat(128))).unwrap();
        assert!(r.resolve_module(&long).is_err());
        let main = module::Version::new("example.com/foo@v1", "").unwrap();
        assert!(r.resolve_module(&main).is_err());
    }

    #[test]
    fn simple() {
        let r = Resolver::from_cue_registry("").unwrap();
        assert_eq!(
            loc(&r, "github.com/x/y", "v0.1.0"),
            Some((
                "registry.cue.works".into(),
                false,
                "github.com/x/y".into(),
                "v0.1.0".into()
            ))
        );
        let r = Resolver::from_cue_registry("myorg.com=myregistry.com/m,localhost:5000").unwrap();
        assert_eq!(
            loc(&r, "myorg.com/foo/bar", "v1.0.0"),
            Some((
                "myregistry.com".into(),
                false,
                "m/myorg.com/foo/bar".into(),
                "v1.0.0".into()
            ))
        );
        assert_eq!(
            loc(&r, "myorg.community/x", "v1.0.0").unwrap().0,
            "localhost:5000"
        );
        assert!(loc(&r, "x.com/y", "").unwrap().1, "localhost is insecure");
        let r = Resolver::from_cue_registry("a.com=none,[::1]:5000+secure").unwrap();
        assert_eq!(loc(&r, "a.com/x", "v0.0.1"), None);
        assert!(!loc(&r, "b.com", "v0.0.1").unwrap().1);
        assert_eq!(r.all_hosts(), [("[::1]:5000".to_owned(), false)]);
        assert!(
            Resolver::from_cue_registry("none")
                .unwrap()
                .resolve("a.com", "")
                .is_none()
        );
        for bad in [
            "a,b",
            ",",
            "=x",
            "a.com=",
            "foo=x.com",
            "x.com+bogus",
            "x.com/A",
            "a.com/x:tag",
            "x.com,y.com+insecure,x.com=x.com+insecure",
        ] {
            assert!(Resolver::from_cue_registry(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn config_file() {
        let r = Resolver::from_cue_registry(
            r#"inline:moduleRegistries: {
	"a.com": {registry: "r.example/x", pathEncoding: "hashAsRepo", prefixForTags: "cue-"}
	"b.com": {registry: "r.example/y", pathEncoding: "hashAsTag"}
	"c.com/sub": {registry: "r.example/z", stripPrefix: true}
}
defaultRegistry: registry: "localhost:1234"
"#,
        )
        .unwrap();
        let ha = format!("{:x}", Sha256::digest(b"a.com/m"));
        assert_eq!(loc(&r, "a.com/m", "v1.0.0").unwrap().2, format!("x/{ha}"));
        assert_eq!(loc(&r, "a.com/m", "v1.0.0").unwrap().3, "cue-v1.0.0");
        let hb = format!("{:x}", Sha256::digest(b"b.com"));
        assert_eq!(
            loc(&r, "b.com", "v1.0.0").unwrap().3,
            format!("{hb}-v1.0.0")
        );
        assert_eq!(loc(&r, "c.com/sub/q", "v1.0.0").unwrap().2, "z/q");
        assert_eq!(loc(&r, "d.com", "v1.0.0").unwrap().0, "localhost:1234");
        assert!(
            Resolver::from_cue_registry(
                "inline:defaultRegistry: {registry: \"x.com\", stripPrefix: true}"
            )
            .is_err()
        );
        assert!(Resolver::from_cue_registry("inline:foo: 1").is_err());
    }

    #[test]
    fn dirs() {
        let env = Env::from_vars([("HOME", "/h"), ("CUE_CONFIG_DIR", "/cfg")]);
        assert_eq!(env.config_dir().unwrap(), PathBuf::from("/cfg"));
        let cache = env.cache_dir().unwrap();
        assert!(cache.ends_with("cue") && cache.starts_with("/h"));
        assert!(Env::from_vars::<&str, &str>([]).cache_dir().is_err());
    }
}
