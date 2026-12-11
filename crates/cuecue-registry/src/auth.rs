//! Credentials: docker `config.json` (with credential helpers) as read by Go's `ociauth`, `cue
//! login` tokens in `$CUE_CONFIG_DIR/logins.json`, and `WWW-Authenticate` challenges.

use crate::config::Env;
use crate::error::{Error, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use cuecue_stdlib::time::Instant;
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

/// A `cue login` token from `logins.json` (`cueconfig.RegistryLogin`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Login {
    pub access_token: String,
    pub token_type: String,
    pub refresh_token: String,
    /// `None` never expires.
    pub expiry: Option<Instant>,
}

impl Login {
    /// `oauth2.Token.Valid`: not expired, with a 10 second margin.
    pub(crate) fn valid(&self, now: i64) -> bool {
        !self.access_token.is_empty() && self.expiry.is_none_or(|e| e.unix_sec - 10 > now)
    }
}

/// oauth2's `time.Now().Add(secs * time.Second)` for a token's `expires_in`: local zone, with
/// nanoseconds, as `logins.json` then stores it.
pub(crate) fn expiry_in(secs: i64) -> Instant {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    let unix_sec = i64::try_from(d.as_secs())
        .unwrap_or(i64::MAX)
        .saturating_add(secs);
    Instant {
        unix_sec,
        nsec: d.subsec_nanos(),
        offset: i64::from(crate::localtime::offset(unix_sec)),
    }
}

/// A JSON value with object members in document order and duplicates kept, as Go's decoder
/// walks them.
enum Json {
    Null,
    Bool,
    Number,
    String(String),
    Array,
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Parses JSON already known to be valid.
    fn parse(s: &str) -> Json {
        let mut p = JsonParser {
            s: s.as_bytes(),
            i: 0,
        };
        p.value()
    }

    /// The kind as Go's `UnmarshalTypeError` names it.
    fn kind(&self) -> &'static str {
        match self {
            Json::Null => "null",
            Json::Bool => "bool",
            Json::Number => "number",
            Json::String(_) => "string",
            Json::Array => "array",
            Json::Object(_) => "object",
        }
    }
}

struct JsonParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl JsonParser<'_> {
    fn peek(&mut self) -> u8 {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.s.get(self.i) {
            self.i += 1;
        }
        self.s.get(self.i).copied().unwrap_or(0)
    }

    fn value(&mut self) -> Json {
        let c = self.peek();
        match c {
            b'{' | b'[' => {
                self.i += 1;
                let mut members = Vec::new();
                let close = if c == b'{' { b'}' } else { b']' };
                if self.peek() == close {
                    self.i += 1;
                } else {
                    loop {
                        if c == b'{' {
                            self.peek();
                            let k = self.string();
                            self.peek(); // the `:`
                            self.i += 1;
                            members.push((k, self.value()));
                        } else {
                            self.value();
                        }
                        let sep = self.peek();
                        self.i += 1;
                        if sep != b',' {
                            break;
                        }
                    }
                }
                if c == b'{' {
                    Json::Object(members)
                } else {
                    Json::Array
                }
            }
            b'"' => Json::String(self.string()),
            b'n' => {
                self.i += 4;
                Json::Null
            }
            b't' | b'f' => {
                self.i += if c == b't' { 4 } else { 5 };
                Json::Bool
            }
            _ => {
                while let Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') = self.s.get(self.i)
                {
                    self.i += 1;
                }
                Json::Number
            }
        }
    }

    fn string(&mut self) -> String {
        let start = self.i;
        self.i += 1;
        while let Some(&c) = self.s.get(self.i) {
            self.i += if c == b'\\' { 2 } else { 1 };
            if c == b'"' {
                break;
            }
        }
        serde_json::from_slice(&self.s[start..self.i.min(self.s.len())]).unwrap_or_default()
    }
}

/// Go's `strings.EqualFold` against an ASCII field name, as `encoding/json` matches names: only
/// `ſ` (to `s`) and the Kelvin sign (to `k`) fold onto ASCII letters.
fn name_matches(key: &str, name: &str) -> bool {
    let fold = |c: char| match c {
        'ſ' => 's',
        '\u{212A}' => 'k',
        c => c.to_ascii_lowercase(),
    };
    key.chars().map(fold).eq(name.chars().map(fold))
}

/// `json.Unmarshal` into `cueconfig.Logins` (go1.27, v1 semantics): the first error in document
/// order; names matched without case; later duplicates win; each map entry decoded afresh;
/// `null` leaves a field as it is.
fn decode_logins(doc: &Json) -> std::result::Result<BTreeMap<String, Login>, String> {
    let type_err = |v: &Json, field: Option<&str>, ty: &str| match field {
        None => format!(
            "json: cannot unmarshal {} into Go value of type {ty}",
            v.kind()
        ),
        Some(f) => format!(
            "json: cannot unmarshal {} into Go struct field Logins.{f} of type {ty}",
            v.kind()
        ),
    };
    let mut registries: Option<BTreeMap<String, Login>> = None;
    let members = match doc {
        Json::Null => return Ok(BTreeMap::new()),
        Json::Object(m) => m,
        v => return Err(type_err(v, None, "cueconfig.Logins")),
    };
    for (key, v) in members {
        if !name_matches(key, "registries") {
            continue;
        }
        let entries = match v {
            Json::Null => {
                registries = None;
                continue;
            }
            Json::Object(e) => e,
            v => {
                return Err(type_err(v, Some(key), "map[string]cueconfig.RegistryLogin"));
            }
        };
        let map = registries.get_or_insert_default();
        for (host, v) in entries {
            let mut login = Login::default();
            let path = format!("{key}.{host}");
            match v {
                Json::Null => {}
                Json::Object(fields) => {
                    for (f, v) in fields {
                        let path = format!("{path}.{f}");
                        let slot = if name_matches(f, "access_token") {
                            &mut login.access_token
                        } else if name_matches(f, "token_type") {
                            &mut login.token_type
                        } else if name_matches(f, "refresh_token") {
                            &mut login.refresh_token
                        } else if name_matches(f, "expiry") {
                            match v {
                                Json::Null => {}
                                Json::String(s) => {
                                    let t = cuecue_stdlib::time::parse_rfc3339_instant(s)
                                        .map_err(|e| e.message().to_owned())?;
                                    login.expiry = Some(t);
                                }
                                v => return Err(type_err(v, Some(&path), "time.Time")),
                            }
                            continue;
                        } else {
                            continue;
                        };
                        match v {
                            Json::Null => {}
                            Json::String(s) => slot.clone_from(s),
                            v => return Err(type_err(v, Some(&path), "string")),
                        }
                    }
                }
                v => return Err(type_err(v, Some(&path), "cueconfig.RegistryLogin")),
            }
            map.insert(host.clone(), login);
        }
    }
    Ok(registries.unwrap_or_default())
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
    // Syntax first, so syntax errors read as before; then Go's typed walk, in document order.
    serde_json::from_slice::<Value>(&data).map_err(|e| bad(e.to_string()))?;
    let text = std::str::from_utf8(&data).map_err(|e| bad(e.to_string()))?;
    let out = decode_logins(&Json::parse(text)).map_err(bad)?;
    // Go ranges over a map here (random order); this takes the hosts in sorted order.
    if let Some(host) = out
        .iter()
        .find(|(_, l)| l.access_token.is_empty())
        .map(|(h, _)| h)
    {
        return Err(bad(format!(
            "invalid {}: missing access_token for registry {host}",
            path.display()
        )));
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
            entry.insert(
                "expiry".into(),
                cuecue_stdlib::time::format_rfc3339_nano(e).into(),
            );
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

    fn instant(unix_sec: i64, nsec: u32, offset: i64) -> Instant {
        Instant {
            unix_sec,
            nsec,
            offset,
        }
    }

    #[test]
    fn valid() {
        let l = Login {
            access_token: "a".into(),
            expiry: Some(instant(100, 0, 0)),
            ..Login::default()
        };
        assert!(l.valid(89) && !l.valid(90));
    }

    /// `json.Unmarshal` into `cueconfig.Logins` as go1.27 does it: the error, or each host's
    /// access token, token type and expiry as RFC 3339 (re-marshalled as Go would).
    #[test]
    #[allow(clippy::too_many_lines)] // a table of cases
    fn decode_logins_like_go() {
        let cases: &[(&str, &str)] = &[
            (
                "[]",
                "json: cannot unmarshal array into Go value of type cueconfig.Logins",
            ),
            ("null", ""),
            (
                "true",
                "json: cannot unmarshal bool into Go value of type cueconfig.Logins",
            ),
            (
                r#"{"registries": 1}"#,
                "json: cannot unmarshal number into Go struct field Logins.registries of type map[string]cueconfig.RegistryLogin",
            ),
            (
                r#"{"REGISTRIES": {"a": {"ACCESS_TOKEN": "t", "Token_Type": "b"}}}"#,
                "a=t,b,",
            ),
            (
                r#"{"REGISTRIE\u017f": {"a": {"access_to\u212aen": "t"}}}"#,
                "a=t,,",
            ),
            (
                r#"{"registries": {"a": {"accesstoken": "t", "Token-Type": "x"}}}"#,
                "a=,,",
            ),
            (
                r#"{"registries": {"a": 1}}"#,
                "json: cannot unmarshal number into Go struct field Logins.registries.a of type cueconfig.RegistryLogin",
            ),
            (r#"{"registries": {"a": null}}"#, "a=,,"),
            (
                r#"{"registries": {"a": {"access_token": "t", "token_type": true, "refresh_token": []}}}"#,
                "json: cannot unmarshal bool into Go struct field Logins.registries.a.token_type of type string",
            ),
            (
                r#"{"registries": {"a.b": {"ACCESS_TOKEN": {}}}}"#,
                "json: cannot unmarshal object into Go struct field Logins.registries.a.b.ACCESS_TOKEN of type string",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "Expiry": 5}}}"#,
                "json: cannot unmarshal number into Go struct field Logins.registries.a.Expiry of type time.Time",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "expiry": "bad"}}}"#,
                r#"parsing time "bad" as "2006-01-02T15:04:05Z07:00": cannot parse "bad" as "2006""#,
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "expiry": "2024-02-30T03:04:05Z"}}}"#,
                r#"parsing time "2024-02-30T03:04:05Z": day out of range"#,
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "expiry": "2024-01-02t03:04:05z"}}}"#,
                r#"parsing time "2024-01-02t03:04:05z" as "2006-01-02T15:04:05Z07:00": cannot parse "t03:04:05z" as "T""#,
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "expiry": "2024-01-02T3:04:05,5+00:00"}}}"#,
                "a=t,,2024-01-02T03:04:05.5Z",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "expiry": "2024-01-02T03:04:05.123456789123+01:00"}}}"#,
                "a=t,,2024-01-02T03:04:05.123456789+01:00",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "expiry": "2024-01-02T03:04:05Z", "expiry": null}}}"#,
                "a=t,,2024-01-02T03:04:05Z",
            ),
            // The first error in document order wins, whatever its kind.
            (
                r#"{"registries": {"a": {"access_token": 1, "expiry": "bad"}}}"#,
                "json: cannot unmarshal number into Go struct field Logins.registries.a.access_token of type string",
            ),
            (
                r#"{"registries": {"a": {"expiry": "", "access_token": 1}}}"#,
                r#"parsing time "" as "2006-01-02T15:04:05Z07:00": cannot parse "" as "2006""#,
            ),
            // Later duplicates win; a map entry starts afresh; `null` leaves a string alone.
            (
                r#"{"registries": {"a": {"access_token": "t", "ACCESS_TOKEN": "u", "access_token": null}}}"#,
                "a=u,,",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "ACCESS_TOKEN": "u", "access_token": "w"}}}"#,
                "a=w,,",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t", "token_type": "x"}, "a": {"access_token": "u"}}}"#,
                "a=u,,",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t"}}, "registries": {"b": {"token_type": "x"}}}"#,
                "a=t,,;b=,x,",
            ),
            (
                r#"{"registries": {"a": {"access_token": "t"}}, "registries": null}"#,
                "",
            ),
            (
                r#"{"registries": {"a\"b": {"access_token": "t", "x": [1, {"y": 2e400}]}}}"#,
                "a\"b=t,,",
            ),
        ];
        for (input, want) in cases {
            let got = match decode_logins(&Json::parse(input)) {
                Err(e) => e,
                Ok(m) => m
                    .iter()
                    .map(|(h, l)| {
                        let e = l
                            .expiry
                            .map_or_else(String::new, cuecue_stdlib::time::format_rfc3339_nano);
                        format!("{h}={},{},{e}", l.access_token, l.token_type)
                    })
                    .collect::<Vec<_>>()
                    .join(";"),
            };
            assert_eq!(&got, want, "{input}");
        }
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
            expiry: Some(instant(1_709_202_615, 500_000_000, 7200)),
        };
        update_login(&path, "registry.cue.works", &l).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("\"expiry\": \"2024-02-29T12:30:15.5+02:00\""),
            "{text}"
        );
        assert_eq!(read_logins(&path).unwrap()["registry.cue.works"], l);
        let _ = std::fs::remove_dir_all(dir);
    }
}
