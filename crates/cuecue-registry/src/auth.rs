//! Credentials: docker `config.json` (with credential helpers) as read by Go's `ociauth`, `cue
//! login` tokens in `$CUE_CONFIG_DIR/logins.json`, and `WWW-Authenticate` challenges.

use crate::config::Env;
use crate::error::{Error, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Credentials for one registry host (`ociauth.ConfigEntry`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Creds {
    /// An `OAuth2` refresh token (docker `identitytoken`).
    pub refresh_token: String,
    /// A bearer token valid for all scopes (docker `registrytoken`).
    pub access_token: String,
    pub username: String,
    pub password: String,
}

#[derive(Clone, Debug, Default)]
struct AuthEntry {
    username: String,
    password: String,
    identity_token: String,
    registry_token: String,
    /// The original `auths` keys this entry was derived from, for URL-form keys.
    derived_from: Vec<String>,
}

/// Docker-style credential configuration.
#[derive(Clone, Debug, Default)]
pub(crate) struct DockerConfig {
    auths: BTreeMap<String, AuthEntry>,
    creds_store: String,
    cred_helpers: BTreeMap<String, String>,
}

impl DockerConfig {
    /// `ociauth.LoadWithEnv`, with Go's `cannot load OCI auth configuration` prefix on errors:
    /// merges `$DOCKER_AUTH_CONFIG`, then `$DOCKER_CONFIG/config.json` (or
    /// `~/.docker/config.json` when `$DOCKER_CONFIG` is unset), then
    /// `$XDG_RUNTIME_DIR/containers/auth.json`; an earlier source wins per host.
    pub(crate) fn load(env: &Env) -> Result<Self> {
        let fail = |m: String| Error::Config(format!("cannot load OCI auth configuration: {m}"));
        // Read in source order; a missing file reads as empty.
        let read = |name: &'static str, p: PathBuf| match std::fs::read(&p) {
            Ok(d) => Ok((name, d)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((name, Vec::new())),
            Err(e) => Err(fail(format!("read {name}: {e}"))),
        };
        let mut sources: Vec<(&str, Vec<u8>)> = Vec::new();
        if let Some(data) = env.get("DOCKER_AUTH_CONFIG") {
            sources.push(("content of $DOCKER_AUTH_CONFIG", data.into_bytes()));
        }
        let home = env
            .get(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .filter(|h| !h.is_empty());
        if let Some(d) = env.get("DOCKER_CONFIG").filter(|d| !d.is_empty()) {
            let p = PathBuf::from(d).join("config.json");
            sources.push(read("file at $DOCKER_CONFIG", p)?);
        } else if let Some(h) = home {
            let p = PathBuf::from(h).join(".docker").join("config.json");
            sources.push(read("file at ~/.docker/config.json", p)?);
        }
        if let Some(d) = env.get("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
            let p = PathBuf::from(d).join("containers").join("auth.json");
            sources.push(read("file at $XDG_RUNTIME_DIR/containers/auth.json", p)?);
        }
        let mut cfg = Self::default();
        for (name, data) in sources {
            if data.is_empty() {
                continue;
            }
            let f = Self::decode(&data).map_err(|e| fail(format!("invalid config {name}: {e}")))?;
            // `mergeInto`.
            for (host, v) in f.auths {
                cfg.auths.entry(host).or_insert(v);
            }
            for (host, v) in f.cred_helpers {
                cfg.cred_helpers.entry(host).or_insert(v);
            }
            if cfg.creds_store.is_empty() {
                cfg.creds_store = f.creds_store;
            }
        }
        Ok(cfg)
    }

    fn decode(data: &[u8]) -> std::result::Result<Self, String> {
        let v: Value = serde_json::from_slice(data).map_err(|e| format!("decode failed: {e}"))?;
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let mut cfg = DockerConfig {
            creds_store: s(&v, "credsStore"),
            cred_helpers: v
                .get("credHelpers")
                .and_then(Value::as_object)
                .map_or_default(|m| {
                    m.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
                        .collect()
                }),
            auths: BTreeMap::new(),
        };
        let Some(auths) = v.get("auths").and_then(Value::as_object) else {
            return Ok(cfg);
        };
        for (addr, a) in auths {
            let mut e = AuthEntry {
                username: s(a, "username"),
                password: s(a, "password"),
                identity_token: s(a, "identitytoken"),
                registry_token: s(a, "registrytoken"),
                derived_from: Vec::new(),
            };
            let auth = s(a, "auth");
            if !auth.is_empty() {
                (e.username, e.password) = decode_auth(&auth)
                    .map_err(|err| format!("cannot decode auth field for {addr:?}: {err}"))?;
            }
            cfg.auths.insert(addr.clone(), e);
        }
        // Entries keyed by URL (`https://host/v1/`) also apply to the bare host, unless the bare
        // host has its own entry.
        let url_keys: Vec<String> = cfg
            .auths
            .keys()
            .filter(|k| k.contains("//"))
            .cloned()
            .collect();
        for addr in url_keys {
            let host = url_host(&addr).to_owned();
            if host == addr {
                continue;
            }
            let entry = cfg.auths[&addr].clone();
            match cfg.auths.get_mut(&host) {
                Some(existing) if existing.derived_from.is_empty() => {}
                Some(existing) => {
                    existing.derived_from.push(addr);
                    existing.derived_from.sort();
                }
                None => {
                    let mut e = entry;
                    e.derived_from = vec![addr];
                    cfg.auths.insert(host, e);
                }
            }
        }
        Ok(cfg)
    }

    /// `EntryForRegistry`: credential helpers first, then `auths`.
    pub(crate) fn entry_for_registry(&self, env: &Env, host: &str) -> Result<Creds> {
        let (helper, explicit) = match self.cred_helpers.get(host) {
            Some(h) => (h.as_str(), true),
            None => (self.creds_store.as_str(), false),
        };
        if !helper.is_empty() {
            match exec_helper(env, helper, host) {
                Ok(c) => return Ok(c),
                Err(HelperError::NotFound(_)) if !explicit => {}
                Err(HelperError::NotFound(m) | HelperError::Failed(m)) => {
                    return Err(Error::Auth {
                        host: host.to_owned(),
                        message: m,
                    });
                }
            }
        }
        let Some(a) = self.auths.get(host) else {
            return Ok(Creds::default());
        };
        let fail = |m: String| {
            Err(Error::Auth {
                host: host.to_owned(),
                message: m,
            })
        };
        if !a.identity_token.is_empty() && !a.username.is_empty() {
            return fail("ambiguous auth credentials".into());
        }
        if a.derived_from.len() > 1 {
            return fail(format!(
                "more than one auths entry for {host:?} ({})",
                a.derived_from.join(", ")
            ));
        }
        Ok(Creds {
            refresh_token: a.identity_token.clone(),
            access_token: a.registry_token.clone(),
            username: a.username.clone(),
            password: a.password.clone(),
        })
    }
}

fn url_host(url: &str) -> &str {
    let s = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    s.split('/').next().unwrap_or(s)
}

fn decode_auth(s: &str) -> std::result::Result<(String, String), String> {
    let raw = B64
        .decode(s)
        .map_err(|_| "invalid base64-encoded string".to_owned())?;
    let raw = String::from_utf8_lossy(&raw);
    match raw.split_once(':') {
        Some((u, p)) if !u.is_empty() => Ok((u.to_owned(), p.trim_matches('\0').to_owned())),
        _ => Err("no username found".into()),
    }
}

enum HelperError {
    NotFound(String),
    Failed(String),
}

/// Runs `docker-credential-<helper> get` with the host on stdin.
fn exec_helper(env: &Env, helper: &str, host: &str) -> std::result::Result<Creds, HelperError> {
    let name = format!("docker-credential-{helper}");
    let mut cmd = Command::new(&name);
    cmd.arg("get")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = env.get("PATH") {
        cmd.env("PATH", path);
    }
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            HelperError::NotFound(format!("helper not found: {name}: {e}"))
        }
        _ => HelperError::Failed(format!("cannot run auth helper: {e}")),
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(host.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| HelperError::Failed(format!("cannot run auth helper: {e}")))?;
    if !out.status.success() {
        let mut t = String::from_utf8_lossy(&out.stdout).into_owned();
        t.push_str(&String::from_utf8_lossy(&out.stderr));
        let t = t.trim();
        if t == "credentials not found in native keychain" {
            return Ok(Creds::default());
        }
        return Err(HelperError::Failed(format!(
            "error getting credentials: {t}"
        )));
    }
    let v: Value =
        serde_json::from_slice(&out.stdout).map_err(|e| HelperError::Failed(e.to_string()))?;
    let user = v.get("Username").and_then(Value::as_str).unwrap_or("");
    let secret = v
        .get("Secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Ok(if user == "<token>" {
        Creds {
            refresh_token: secret,
            ..Creds::default()
        }
    } else {
        Creds {
            username: user.to_owned(),
            password: secret,
            ..Creds::default()
        }
    })
}

/// A `cue login` token from `logins.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Login {
    pub access_token: String,
    pub token_type: String,
    pub refresh_token: String,
    /// Expiry as seconds since the Unix epoch; `None` never expires.
    pub expiry: Option<i64>,
}

impl Login {
    /// `oauth2.Token.Valid`: not expired, with a 10 second margin.
    pub(crate) fn valid(&self, now: i64) -> bool {
        !self.access_token.is_empty() && self.expiry.is_none_or(|e| e - 10 > now)
    }
}

/// `cueconfig.LoginConfigPath`.
pub(crate) fn logins_path(env: &Env) -> Option<PathBuf> {
    env.config_dir().ok().map(|d| d.join("logins.json"))
}

/// Reads `logins.json`; a missing file means no logins.
pub(crate) fn read_logins(path: &Path) -> Result<BTreeMap<String, Login>> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(Error::io(path, e)),
    };
    let bad = |m: String| Error::Config(format!("cannot load CUE registry logins: {m}"));
    let v: Value = serde_json::from_slice(&data).map_err(|e| bad(e.to_string()))?;
    // Go's `encoding/json` type error for `Logins.Registries`.
    // ponytail: only the top-level field is type-checked; nested fields read leniently.
    let json_kind = match v.get("registries") {
        Some(Value::String(_)) => Some("string"),
        Some(Value::Number(_)) => Some("number"),
        Some(Value::Bool(_)) => Some("bool"),
        Some(Value::Array(_)) => Some("array"),
        _ => None,
    };
    if let Some(k) = json_kind {
        return Err(bad(format!(
            "json: cannot unmarshal {k} into Go struct field Logins.registries of type map[string]cueconfig.RegistryLogin"
        )));
    }
    let mut out = BTreeMap::new();
    for (host, l) in v
        .get("registries")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let s = |k: &str| l.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let login = Login {
            access_token: s("access_token"),
            token_type: s("token_type"),
            refresh_token: s("refresh_token"),
            expiry: l
                .get("expiry")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339),
        };
        if login.access_token.is_empty() {
            return Err(bad(format!(
                "invalid {}: missing access_token for registry {host}",
                path.display()
            )));
        }
        out.insert(host.clone(), login);
    }
    Ok(out)
}

/// `cueconfig.UpdateRegistryLogin`: stores a refreshed token, under `logins.json.lock`.
pub(crate) fn update_login(path: &Path, host: &str, login: &Login) -> Result<()> {
    let io = |e| Error::io(path, e);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let lock_path = path.with_extension("json.lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(io)?;
    lock.lock().map_err(io)?;
    let mut logins = read_logins(path)?;
    logins.insert(host.to_owned(), login.clone());
    // Go's `json.MarshalIndent(logins, "", "\t")`: map keys sorted, struct fields in order.
    let mut registries = serde_json::Map::new();
    for (h, l) in &logins {
        let mut entry = serde_json::Map::new();
        entry.insert("access_token".into(), l.access_token.clone().into());
        if !l.token_type.is_empty() {
            entry.insert("token_type".into(), l.token_type.clone().into());
        }
        if !l.refresh_token.is_empty() {
            entry.insert("refresh_token".into(), l.refresh_token.clone().into());
        }
        if let Some(e) = l.expiry {
            entry.insert("expiry".into(), format_rfc3339(e).into());
        }
        registries.insert(h.clone(), Value::Object(entry));
    }
    let doc = serde_json::json!({ "registries": registries });
    // Two-space indents become tabs; JSON strings never hold a raw newline.
    let pretty = serde_json::to_string_pretty(&doc).map_err(|e| Error::Config(e.to_string()))?;
    let mut body = Vec::new();
    for line in pretty.lines() {
        let text = line.trim_start_matches(' ');
        body.extend(std::iter::repeat_n(b'\t', (line.len() - text.len()) / 2));
        body.extend_from_slice(text.as_bytes());
        body.push(b'\n');
    }
    let tmp = path.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&tmp)
        .and_then(|mut f| f.write_all(&body))
        .map_err(io)?;
    std::fs::rename(&tmp, path).map_err(io)
}

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
        .try_into()
        .unwrap_or(i64::MAX)
}

/// Parses an RFC 3339 timestamp to Unix seconds (fractions dropped).
#[allow(clippy::many_single_char_names)]
pub(crate) fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d, h, mi, sec) = (
        num(0..4)?,
        num(5..7)?,
        num(8..10)?,
        num(11..13)?,
        num(14..16)?,
        num(17..19)?,
    );
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let offset = match b.get(i)? {
        b'Z' | b'z' if i + 1 == b.len() => 0,
        c @ (b'+' | b'-') if i + 6 == b.len() && b[i + 3] == b':' => {
            let o = num(i + 1..i + 3)? * 3600 + num(i + 4..i + 6)? * 60;
            if *c == b'-' { -o } else { o }
        }
        _ => return None,
    };
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec - offset)
}

/// Formats Unix seconds as RFC 3339 in UTC.
pub(crate) fn format_rfc3339(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

// Howard Hinnant's civil calendar algorithms.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A parsed `WWW-Authenticate` challenge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Challenge {
    /// Lower-cased scheme, e.g. `bearer` or `basic`.
    pub scheme: String,
    pub params: BTreeMap<String, String>,
}

impl Challenge {
    /// Parses `Scheme k="v", k2=v2`.
    pub(crate) fn parse(h: &str) -> Option<Self> {
        let h = h.trim();
        let (scheme, mut rest) = h.split_once(' ').unwrap_or((h, ""));
        if scheme.is_empty() {
            return None;
        }
        let mut params = BTreeMap::new();
        loop {
            rest = rest.trim_start_matches([' ', ',']);
            let Some((key, after)) = rest.split_once('=') else {
                break;
            };
            let key = key.trim().to_ascii_lowercase();
            let (val, after) = if let Some(q) = after.strip_prefix('"') {
                let mut val = String::new();
                let mut chars = q.char_indices();
                let mut end = q.len();
                while let Some((i, c)) = chars.next() {
                    match c {
                        '\\' => val.extend(chars.next().map(|(_, c)| c)),
                        '"' => {
                            end = i + 1;
                            break;
                        }
                        c => val.push(c),
                    }
                }
                (val, &q[end..])
            } else {
                let end = after.find(',').unwrap_or(after.len());
                (after[..end].trim().to_owned(), &after[end..])
            };
            params.insert(key, val);
            rest = after;
        }
        Some(Challenge {
            scheme: scheme.to_ascii_lowercase(),
            params,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn docker_config() {
        let auth = B64.encode("user:pass\0");
        let cfg = DockerConfig::decode(
            format!(r#"{{"auths": {{"https://reg.example/v1/": {{"auth": "{auth}"}}, "tok.example": {{"identitytoken": "rt"}}}}}}"#)
                .as_bytes(),
        )
        .unwrap();
        let env = Env::from_vars([("PATH", "")]);
        let c = cfg.entry_for_registry(&env, "reg.example").unwrap();
        assert_eq!((c.username.as_str(), c.password.as_str()), ("user", "pass"));
        assert_eq!(
            cfg.entry_for_registry(&env, "tok.example")
                .unwrap()
                .refresh_token,
            "rt"
        );
        assert_eq!(
            cfg.entry_for_registry(&env, "other").unwrap(),
            Creds::default()
        );
        // A missing creds store falls back to `auths`; an explicit helper does not.
        let cfg = DockerConfig::decode(
            br#"{"credsStore": "nonexistent-zz", "credHelpers": {"h.example": "nonexistent-zz"}}"#,
        )
        .unwrap();
        assert_eq!(cfg.entry_for_registry(&env, "x").unwrap(), Creds::default());
        assert!(cfg.entry_for_registry(&env, "h.example").is_err());
        let dup = DockerConfig::decode(
            br#"{"auths": {"https://a.example/x": {"username": "u", "password": "p"}, "http://a.example/y": {"username": "u", "password": "p"}}}"#,
        )
        .unwrap();
        assert!(dup.entry_for_registry(&env, "a.example").is_err());
    }

    #[test]
    fn challenges() {
        let c = Challenge::parse(r#"Bearer realm="https://auth.example/token",service="reg",scope="repository:a/b:pull,push""#).unwrap();
        assert_eq!(c.scheme, "bearer");
        assert_eq!(c.params["realm"], "https://auth.example/token");
        assert_eq!(c.params["scope"], "repository:a/b:pull,push");
        assert_eq!(
            Challenge::parse("Basic realm=x").unwrap().params["realm"],
            "x"
        );
    }

    #[test]
    fn times() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339("2024-02-29T12:30:15.123456789+02:00"),
            Some(1_709_202_615)
        );
        assert_eq!(format_rfc3339(1_709_202_615), "2024-02-29T10:30:15Z");
        assert_eq!(parse_rfc3339("garbage"), None);
        let l = Login {
            access_token: "a".into(),
            token_type: String::new(),
            refresh_token: String::new(),
            expiry: Some(100),
        };
        assert!(l.valid(89) && !l.valid(90));
    }

    #[test]
    fn logins_roundtrip() {
        let dir = std::env::temp_dir().join(format!("cuecue-logins-{}", std::process::id()));
        let path = dir.join("logins.json");
        assert!(read_logins(&path).unwrap().is_empty());
        let l = Login {
            access_token: "a".into(),
            token_type: "Bearer".into(),
            refresh_token: "r".into(),
            expiry: Some(1_709_202_615),
        };
        update_login(&path, "registry.cue.works", &l).unwrap();
        assert_eq!(read_logins(&path).unwrap()["registry.cue.works"], l);
        let _ = std::fs::remove_dir_all(dir);
    }
}
