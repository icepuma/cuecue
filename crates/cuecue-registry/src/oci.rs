//! A blocking OCI distribution client with registry auth (Go's `ociclient` + `ociauth`).
//!
//! Only the read side is implemented: manifests by tag, blobs by digest (verified while
//! streaming) and tag listing.

use crate::auth::{self, Challenge, Creds, DockerConfig, Login};
use crate::config::{Env, Location};
use crate::error::{Error, Result};
use crate::httplog;
use serde_json::Value;
use sha2::{Digest as _, Sha256, Sha512};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, PoisonError};
use ureq::Body;
use ureq::http::Response;

const MANIFEST_ACCEPT: &[&str] = &[
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.oci.artifact.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "*/*",
];
/// `ociclient.DefaultListPageSize`.
const LIST_PAGE_SIZE: usize = 1000;
/// Manifests larger than this are rejected (the OCI spec suggests registries cap at 4 MiB).
const MAX_MANIFEST: u64 = 4 << 20;
const OAUTH_CLIENT_ID: &str = "cuelabs-ociauth";

#[derive(Default)]
struct HostState {
    creds: Option<Creds>,
    challenge: Option<Challenge>,
    /// (scope, token, expiry in Unix seconds).
    tokens: Vec<(String, String, i64)>,
    refresh_token: String,
}

#[derive(Default)]
struct State {
    docker: Option<Arc<DockerConfig>>,
    logins: Option<BTreeMap<String, Login>>,
    hosts: HashMap<String, HostState>,
}

/// HTTP client shared by all registries; holds per-host auth state.
pub(crate) struct Client {
    agent: ureq::Agent,
    env: Env,
    /// `CUE_DEBUG=http`.
    log: bool,
    state: Mutex<State>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

/// A fetched manifest.
pub(crate) struct Manifest {
    pub bytes: Vec<u8>,
    pub media_type: String,
}

impl Client {
    // ring is deprecated in rustls 0.23.48 for lacking post-quantum key exchange; aws-lc-rs
    // would need a C/CMake toolchain. ponytail: revisit when rustls ships a pure-Rust PQ provider.
    #[allow(deprecated)]
    pub(crate) fn new(env: Env) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(tls)
            .user_agent(httplog::user_agent())
            .redirect_auth_headers(ureq::config::RedirectAuthHeaders::SameHost)
            .build()
            .new_agent();
        Client {
            agent,
            log: httplog::enabled(&env),
            env,
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `GET /v2/<repo>/manifests/<tag>`; `None` if the registry says it does not exist.
    pub(crate) fn get_manifest(&self, loc: &Location, module: &str) -> Result<Option<Manifest>> {
        let url = format!("{}/manifests/{}", base(loc), loc.tag);
        let mut resp = self
            .get(&url, loc, MANIFEST_ACCEPT)
            .map_err(|e| request_err(e, loc, module, &url))?;
        if !resp.status().is_success() {
            return not_found_or_err(resp, loc, module);
        }
        let media_type = header(&resp, "content-type").unwrap_or_default();
        let expected = header(&resp, "docker-content-digest");
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(MAX_MANIFEST)
            .read_to_vec()
            .map_err(|e| net(loc, &e))?;
        if let Some(want) = expected {
            let mut v = Verifier::new(&want, "manifest")?;
            v.update(&bytes);
            v.finish(bytes.len() as u64, None)?;
        }
        Ok(Some(Manifest { bytes, media_type }))
    }

    /// `GET /v2/<repo>/blobs/<digest>`, streaming into `out` and verifying digest and size.
    pub(crate) fn get_blob(
        &self,
        loc: &Location,
        module: &str,
        digest: &str,
        size: u64,
        out: &mut dyn Write,
    ) -> Result<()> {
        let mut v = Verifier::new(digest, &format!("blob {digest} of {module}"))?;
        let url = format!("{}/blobs/{digest}", base(loc));
        let resp = self
            .get(&url, loc, &[])
            .map_err(|e| request_err(e, loc, module, &url))?;
        if !resp.status().is_success() {
            not_found_or_err::<()>(resp, loc, module)?;
            return Err(Error::NotFound {
                module: module.to_owned(),
                host: Some(loc.host.clone()),
            });
        }
        // Read one byte past the declared size so oversized blobs are caught.
        let mut r = resp.into_body().into_reader().take(size.saturating_add(1));
        let mut buf = vec![0; 64 << 10];
        let mut n_total = 0u64;
        loop {
            let n = r.read(&mut buf).map_err(|e| Error::Network {
                host: loc.host.clone(),
                message: e.to_string(),
            })?;
            if n == 0 {
                break;
            }
            n_total += n as u64;
            v.update(&buf[..n]);
            out.write_all(&buf[..n])
                .map_err(|e| Error::io("<blob>", e))?;
        }
        v.finish(n_total, Some(size))
    }

    /// `GET /v2/<repo>/tags/list?n=1000`, paging as Go's `ociclient` does: a short or overlong
    /// page is the last, else the `Link` header or a `last` parameter gives the next. `None` if
    /// the repository does not exist.
    pub(crate) fn list_tags(&self, loc: &Location, module: &str) -> Result<Option<Vec<String>>> {
        let scheme = if loc.insecure { "http" } else { "https" };
        let mut url = format!("{}/tags/list?n={LIST_PAGE_SIZE}", base(loc));
        let mut tags = Vec::new();
        loop {
            let mut resp = self
                .get(&url, loc, &[])
                .map_err(|e| request_err(e, loc, module, &url))?;
            if !resp.status().is_success() {
                return not_found_or_err::<()>(resp, loc, module).map(|_| None);
            }
            let next = header(&resp, "link").and_then(|l| parse_next_link(&l));
            let body = resp
                .body_mut()
                .with_config()
                .limit(64 << 20)
                .read_to_vec()
                .map_err(|e| net(loc, &e))?;
            let v: Value = serde_json::from_slice(&body)
                .map_err(|e| registry_err(loc, module, 200, format!("invalid tag list: {e}")))?;
            let page: Vec<String> = v
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            if page.len() != LIST_PAGE_SIZE {
                tags.extend(page);
                return Ok(Some(tags));
            }
            url = match next {
                Some(n) if n.starts_with('/') => format!("{scheme}://{}{n}", loc.host),
                Some(n) => n,
                None => {
                    let mut u = format!("{}/tags/list", base(loc));
                    query(&mut u, "last", page.last().map_or("", String::as_str));
                    query(&mut u, "n", &LIST_PAGE_SIZE.to_string());
                    u
                }
            };
            tags.extend(page);
        }
    }

    /// Sends a GET with whatever auth we have, answering one 401 challenge.
    fn get(&self, url: &str, loc: &Location, accept: &[&str]) -> Result<Response<Body>> {
        self.request(&Req {
            method: "GET",
            url,
            accept,
            ..Req::pull(loc)
        })
    }

    /// `HEAD /v2/<repo>/blobs/<digest>` (`ResolveBlob`): the blob's size, if the registry has
    /// it.
    pub(crate) fn resolve_blob(&self, loc: &Location, digest: &str) -> Result<Option<u64>> {
        self.head(&format!("{}/blobs/{digest}", base(loc)), loc, &[])
    }

    /// POSTs a form without registry auth (the OAuth endpoints): status and body.
    pub(crate) fn post_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
        redact: Option<(&str, &str)>,
    ) -> std::result::Result<(u16, Vec<u8>), String> {
        let body = form_body(form);
        let mut resp = self.exec(
            "POST",
            url,
            &[("Content-Type", FORM)],
            Some(body.as_bytes()),
            redact,
        )?;
        let body = resp
            .body_mut()
            .with_config()
            .limit(1 << 20)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        Ok((resp.status().as_u16(), body))
    }

    /// `HEAD /v2/<repo>/manifests/<digest>` (`ResolveManifest`): whether the registry has it.
    pub(crate) fn has_manifest(&self, loc: &Location, digest: &str) -> Result<bool> {
        Ok(self
            .head(
                &format!("{}/manifests/{digest}", base(loc)),
                loc,
                MANIFEST_ACCEPT,
            )?
            .is_some())
    }

    fn head(&self, url: &str, loc: &Location, accept: &[&str]) -> Result<Option<u64>> {
        let resp = self.request(&Req {
            method: "HEAD",
            url,
            accept,
            ..Req::pull(loc)
        })?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        Ok(Some(
            header(&resp, "content-length")
                .and_then(|l| l.parse().ok())
                .unwrap_or(0),
        ))
    }

    /// `Referrers`: the descriptors of the manifests whose subject is `digest`, from the
    /// referrers API or, where the registry lacks it, the referrers tag (`sha256-<hex>`).
    pub(crate) fn referrers(
        &self,
        loc: &Location,
        module: &str,
        digest: &str,
    ) -> std::result::Result<Vec<Value>, String> {
        let url = format!("{}/referrers/{digest}", base(loc));
        let resp = self.get(&url, loc, &[]).map_err(|e| e.to_string())?;
        let body = if resp.status().as_u16() == 404 {
            let tag_loc = Location {
                tag: digest.replacen(':', "-", 1),
                ..loc.clone()
            };
            match self.get_manifest(&tag_loc, module) {
                Ok(Some(m)) => m.bytes,
                Ok(None) => return Ok(Vec::new()),
                Err(e) => return Err(e.to_string()),
            }
        } else {
            let mut resp = expect_status(resp, 200)?;
            resp.body_mut()
                .with_config()
                .limit(MAX_MANIFEST)
                .read_to_vec()
                .map_err(|e| e.to_string())?
        };
        let v: Value = serde_json::from_slice(&body)
            .map_err(|e| format!("cannot unmarshal referrers response: {e}"))?;
        Ok(v.get("manifests")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// `PushBlob`: starts an upload with `POST /v2/<repo>/blobs/uploads/`, then `PUT`s the
    /// content to the returned location. A failure is the registry's HTTP error message.
    pub(crate) fn push_blob(
        &self,
        loc: &Location,
        digest: &str,
        data: &[u8],
    ) -> std::result::Result<(), String> {
        let url = format!("{}/blobs/uploads/", base(loc));
        let resp = self
            .request(&Req {
                method: "POST",
                url: &url,
                ..Req::push(loc)
            })
            .map_err(|e| e.to_string())?;
        let resp = expect_status(resp, 202)?;
        let location =
            header(&resp, "location").ok_or_else(|| "no Location found in response".to_owned())?;
        let mut put = if location.starts_with('/') {
            let scheme = if loc.insecure { "http" } else { "https" };
            format!("{scheme}://{}{location}", loc.host)
        } else {
            location
        };
        query(&mut put, "digest", digest);
        let range = format!("0-{}", data.len().saturating_sub(1));
        let resp = self
            .request(&Req {
                method: "PUT",
                url: &put,
                content_type: Some("application/octet-stream"),
                content_range: Some(range.as_str()),
                body: Some(data),
                ..Req::push(loc)
            })
            .map_err(|e| e.to_string())?;
        expect_status(resp, 201).map(drop)
    }

    /// `PushManifest`: `PUT /v2/<repo>/manifests/<tag>`.
    pub(crate) fn push_manifest(
        &self,
        loc: &Location,
        tag: &str,
        data: &[u8],
        media_type: &str,
    ) -> std::result::Result<(), String> {
        let url = format!("{}/manifests/{tag}", base(loc));
        let resp = self
            .request(&Req {
                method: "PUT",
                url: &url,
                content_type: Some(media_type),
                body: Some(data),
                ..Req::push(loc)
            })
            .map_err(|e| e.to_string())?;
        expect_status(resp, 201).map(drop)
    }

    /// Sends a request with whatever auth we have for its scope, answering one 401 challenge.
    fn request(&self, r: &Req<'_>) -> Result<Response<Body>> {
        let (loc, scope) = (r.loc, r.scope.as_str());
        let auth = self.auth_header(loc, scope)?;
        let resp = self.send(r, auth.as_deref())?;
        if resp.status().as_u16() != 401 {
            return Ok(resp);
        }
        let Some(challenge) = header(&resp, "www-authenticate").and_then(|h| Challenge::parse(&h))
        else {
            return Ok(resp);
        };
        let (auth, acquired) = self.auth_from_challenge(loc, scope, &challenge)?;
        let Some(auth) = auth else { return Ok(resp) };
        let resp = self.send(r, Some(&auth))?;
        if resp.status().as_u16() != 401 || !acquired {
            return Ok(resp);
        }
        // A 401 even with a token the server just gave us: Go's `ociauth` answers as if it
        // were Forbidden (403), with a DENIED error.
        let body = br#"{"errors":[{"code":"DENIED","message":"unauthorized response with freshly acquired auth token"}]}"#;
        Response::builder()
            .status(403)
            .header("Content-Type", "application/json")
            .body(
                Body::builder()
                    .mime_type("application/json")
                    .data(body.to_vec()),
            )
            .map_err(|e| net(loc, &e))
    }

    fn send(&self, r: &Req<'_>, auth: Option<&str>) -> Result<Response<Body>> {
        let mut headers: Vec<(&str, &str)> = r.accept.iter().map(|a| ("Accept", *a)).collect();
        if let Some(a) = auth {
            headers.push(("Authorization", a));
        }
        if let Some(ct) = r.content_type {
            headers.push(("Content-Type", ct));
        }
        if let Some(cr) = r.content_range {
            headers.push(("Content-Range", cr));
        }
        self.exec(r.method, r.url, &headers, r.body, None)
            .map_err(|e| net(r.loc, &e))
    }

    /// Runs one HTTP request. Every request goes through here, so `CUE_DEBUG=http` logs it.
    fn exec(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        redact: Option<(&str, &str)>,
    ) -> std::result::Result<Response<Body>, String> {
        let ua = httplog::user_agent();
        let mut all = headers.to_vec();
        all.push(("User-Agent", &ua));
        let log = self
            .log
            .then(|| httplog::Exchange::request(method, url, &all, body, redact));
        let mut req = ureq::http::Request::builder().method(method).uri(url);
        for (k, v) in &all {
            req = req.header(*k, *v);
        }
        // Like Go, send a body-less POST or PUT with `Content-Length: 0`.
        let body = body.or(matches!(method, "POST" | "PUT" | "PATCH").then_some(&[][..]));
        let res = match body {
            Some(b) => req.body(b).map(|q| self.agent.run(q)),
            None => req.body(()).map(|q| self.agent.run(q)),
        };
        match res
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
        {
            Ok(r) => Ok(match &log {
                Some(x) => x.response(r),
                None => r,
            }),
            Err(e) => {
                if let Some(x) = &log {
                    x.error(&e);
                }
                Err(e)
            }
        }
    }

    fn docker(&self) -> Result<Arc<DockerConfig>> {
        if let Some(d) = &self.lock().docker {
            return Ok(d.clone());
        }
        let d = Arc::new(DockerConfig::load(&self.env)?);
        self.lock().docker = Some(d.clone());
        Ok(d)
    }

    fn creds(&self, host: &str) -> Result<Creds> {
        if let Some(c) = self.lock().hosts.get(host).and_then(|h| h.creds.clone()) {
            return Ok(c);
        }
        let c = self.docker()?.entry_for_registry(&self.env, host)?;
        let mut st = self.lock();
        let h = st.hosts.entry(host.to_owned()).or_default();
        if h.refresh_token.is_empty() {
            h.refresh_token.clone_from(&c.refresh_token);
        }
        if !c.access_token.is_empty() {
            h.tokens
                .push((String::new(), c.access_token.clone(), i64::MAX));
        }
        h.creds = Some(c.clone());
        Ok(c)
    }

    /// The `Authorization` header to send before any challenge.
    fn auth_header(&self, loc: &Location, scope: &str) -> Result<Option<String>> {
        let creds = self.creds(&loc.host)?;
        let now = auth::now_unix();
        let (challenge, refresh) = {
            let mut st = self.lock();
            let h = st.hosts.entry(loc.host.clone()).or_default();
            h.tokens.retain(|t| t.2 > now + 1);
            if let Some(t) = h.tokens.iter().find(|t| t.0.is_empty() || t.0 == scope) {
                return Ok(Some(format!("Bearer {}", t.1)));
            }
            (h.challenge.clone(), h.refresh_token.clone())
        };
        if let Some(login) = self.cue_login(loc)? {
            return Ok(Some(format!("Bearer {}", login.access_token)));
        }
        match challenge {
            Some(c) if c.scheme == "bearer" && !refresh.is_empty() => Ok(Some(format!(
                "Bearer {}",
                self.acquire_token(loc, &c, &[scope], &creds)?
            ))),
            Some(c)
                if c.scheme != "bearer"
                    && !creds.username.is_empty()
                    && !creds.password.is_empty() =>
            {
                Ok(Some(basic(&creds)))
            }
            _ => Ok(None),
        }
    }

    fn auth_from_challenge(
        &self,
        loc: &Location,
        scope: &str,
        c: &Challenge,
    ) -> Result<(Option<String>, bool)> {
        let creds = self.creds(&loc.host)?;
        self.lock()
            .hosts
            .entry(loc.host.clone())
            .or_default()
            .challenge = Some(c.clone());
        if c.scheme == "bearer" {
            let mut scopes = vec![scope];
            if let Some(s) = c
                .params
                .get("scope")
                .filter(|s| s.as_str() != scope && !s.is_empty())
            {
                scopes.insert(0, s);
            }
            return Ok((
                Some(format!(
                    "Bearer {}",
                    self.acquire_token(loc, c, &scopes, &creds)?
                )),
                true,
            ));
        }
        if !creds.username.is_empty() && !creds.password.is_empty() {
            return Ok((Some(basic(&creds)), false));
        }
        Ok((None, false))
    }

    /// Fetches a token from the challenge's realm: a refresh-token POST if we have one, else a
    /// GET with basic credentials (or anonymously).
    fn acquire_token(
        &self,
        loc: &Location,
        c: &Challenge,
        scopes: &[&str],
        creds: &Creds,
    ) -> Result<String> {
        let fail = |m: String| Error::Auth {
            host: loc.host.clone(),
            message: m,
        };
        let realm = c
            .params
            .get("realm")
            .filter(|r| !r.is_empty())
            .ok_or_else(|| fail("malformed Www-Authenticate header (missing realm)".into()))?;
        let service = c.params.get("service").cloned().unwrap_or_default();
        let scope_str = scopes.join(" ");
        let refresh = self
            .lock()
            .hosts
            .get(&loc.host)
            .map_or_default(|h| h.refresh_token.clone());
        let mut resp = None;
        if !refresh.is_empty() {
            let mut form = vec![("scope", scope_str.as_str())];
            if !service.is_empty() {
                form.push(("service", &service));
            }
            form.extend([
                ("client_id", OAUTH_CLIENT_ID),
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
            ]);
            let body = form_body(&form);
            let r = self
                .exec(
                    "POST",
                    realm,
                    &[("Content-Type", FORM)],
                    Some(body.as_bytes()),
                    None,
                )
                .map_err(fail)?;
            if r.status().as_u16() != 404 {
                resp = Some(r);
            }
        }
        let mut resp = if let Some(r) = resp {
            r
        } else {
            let mut url = realm.clone();
            for s in scopes {
                query(&mut url, "scope", s);
            }
            if !service.is_empty() {
                query(&mut url, "service", &service);
            }
            let auth = basic(creds);
            let headers: &[(&str, &str)] =
                if !creds.username.is_empty() && !creds.password.is_empty() {
                    &[("Authorization", &auth)]
                } else {
                    &[]
                };
            self.exec("GET", &url, headers, None, None).map_err(fail)?
        };
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(1 << 20)
            .read_to_vec()
            .map_err(|e| fail(e.to_string()))?;
        if status != 200 {
            return Err(fail(format!(
                "token request failed: {status}: {}",
                wire_message(&body)
            )));
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|e| fail(format!("malformed JSON token in response: {e}")))?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let token = Some(s("token"))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| s("access_token"));
        if token.is_empty() {
            return Err(fail("no access token found in auth server response".into()));
        }
        let expires_in = v
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|&e| e > 0)
            .unwrap_or(60);
        let mut st = self.lock();
        let h = st.hosts.entry(loc.host.clone()).or_default();
        if !s("refresh_token").is_empty() {
            h.refresh_token = s("refresh_token");
        }
        for sc in scopes {
            h.tokens.push((
                (*sc).to_owned(),
                token.clone(),
                auth::now_unix() + expires_in,
            ));
        }
        Ok(token)
    }

    /// The `cue login` token for this host, refreshed if expired.
    fn cue_login(&self, loc: &Location) -> Result<Option<Login>> {
        let path = auth::logins_path(&self.env);
        let login = {
            let mut st = self.lock();
            if st.logins.is_none() {
                st.logins = Some(match &path {
                    Some(p) => auth::read_logins(p)?,
                    None => BTreeMap::new(),
                });
            }
            st.logins.as_ref().and_then(|l| l.get(&loc.host).cloned())
        };
        let Some(login) = login else { return Ok(None) };
        let now = auth::now_unix();
        if login.valid(now) {
            return Ok(Some(login));
        }
        // OAuth2 refresh against the registry's token endpoint, as `cue login` set it up.
        let fail = |m: String| Error::Auth {
            host: loc.host.clone(),
            message: format!("cannot refresh cue login token: {m}"),
        };
        if login.refresh_token.is_empty() {
            return Err(fail("token expired; run 'cue login' again".into()));
        }
        let scheme = if loc.insecure { "http" } else { "https" };
        let url = format!("{scheme}://{}/login/oauth/token", loc.host);
        let body = form_body(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", login.refresh_token.as_str()),
        ]);
        let mut resp = self
            .exec(
                "POST",
                &url,
                &[("Content-Type", FORM)],
                Some(body.as_bytes()),
                None,
            )
            .map_err(fail)?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(1 << 20)
            .read_to_vec()
            .map_err(|e| fail(e.to_string()))?;
        if status != 200 {
            return Err(fail(format!(
                "{status}: {}",
                String::from_utf8_lossy(&body)
            )));
        }
        let v: Value = serde_json::from_slice(&body).map_err(|e| fail(e.to_string()))?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let new = Login {
            access_token: s("access_token"),
            token_type: Some(s("token_type"))
                .filter(|t| !t.is_empty())
                .unwrap_or(login.token_type.clone()),
            refresh_token: Some(s("refresh_token"))
                .filter(|t| !t.is_empty())
                .unwrap_or(login.refresh_token.clone()),
            expiry: v
                .get("expires_in")
                .and_then(Value::as_i64)
                .filter(|&e| e > 0)
                .map(auth::expiry_in),
        };
        if new.access_token.is_empty() {
            return Err(fail("server response missing access_token".into()));
        }
        if let Some(p) = &path {
            auth::update_login(p, &loc.host, &new)?;
        }
        if let Some(l) = self.lock().logins.as_mut() {
            l.insert(loc.host.clone(), new.clone());
        }
        Ok(Some(new))
    }
}

/// One registry request: its auth scope, headers and body.
struct Req<'a> {
    loc: &'a Location,
    scope: String,
    method: &'static str,
    url: &'a str,
    accept: &'a [&'a str],
    content_type: Option<&'a str>,
    content_range: Option<&'a str>,
    body: Option<&'a [u8]>,
}

impl<'a> Req<'a> {
    /// A request needing pull access to the repository.
    fn pull(loc: &'a Location) -> Self {
        Self::scoped(loc, format!("repository:{}:pull", loc.repository))
    }

    /// A request needing pull and push access to the repository.
    fn push(loc: &'a Location) -> Self {
        Self::scoped(loc, format!("repository:{}:pull,push", loc.repository))
    }

    fn scoped(loc: &'a Location, scope: String) -> Self {
        Req {
            loc,
            scope,
            method: "GET",
            url: "",
            accept: &[],
            content_type: None,
            content_range: None,
            body: None,
        }
    }
}

/// The response if it has the status the request expects, else the registry's error as Go's
/// `registryError` renders it.
fn expect_status(
    mut resp: Response<Body>,
    want: u16,
) -> std::result::Result<Response<Body>, String> {
    let status = resp.status().as_u16();
    if status == want {
        return Ok(resp);
    }
    let retry_after = header(&resp, "retry-after");
    let body = resp
        .body_mut()
        .with_config()
        .limit(1 << 20)
        .read_to_vec()
        .unwrap_or_default();
    Err(http_error(status, &body, retry_after.as_deref()))
}

fn base(loc: &Location) -> String {
    let scheme = if loc.insecure { "http" } else { "https" };
    format!("{scheme}://{}/v2/{}", loc.host, loc.repository)
}

fn header(resp: &Response<Body>, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(String::from)
}

fn basic(c: &Creds) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", c.username, c.password))
    )
}

fn net(loc: &Location, e: &dyn std::fmt::Display) -> Error {
    Error::Network {
        host: loc.host.clone(),
        message: e.to_string(),
    }
}

/// A failure inside the HTTP round trip (authentication, the network) as Go's `ociclient`
/// reports it, `cannot do HTTP request: Get "<url>": <err>`, for module `module`.
fn request_err(e: Error, loc: &Location, module: &str, url: &str) -> Error {
    match e {
        Error::Auth { message, .. } | Error::Network { message, .. } => registry_err(
            loc,
            module,
            0,
            format!("cannot do HTTP request: Get {url:?}: {message}"),
        ),
        e => e,
    }
}

fn registry_err(loc: &Location, module: &str, status: u16, message: String) -> Error {
    Error::Registry {
        module: module.to_owned(),
        host: loc.host.clone(),
        status,
        message,
    }
}

/// Maps a failed response to `Ok(None)` for "does not exist" (403, 404, `NAME_UNKNOWN`,
/// `NAME_INVALID`, as Go's `isNotExist`), else to an error.
fn not_found_or_err<T>(
    mut resp: Response<Body>,
    loc: &Location,
    module: &str,
) -> Result<Option<T>> {
    let status = resp.status().as_u16();
    let retry_after = header(&resp, "retry-after");
    let body = resp
        .body_mut()
        .with_config()
        .limit(1 << 20)
        .read_to_vec()
        .unwrap_or_default();
    let code = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.pointer("/errors/0/code")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    if matches!(status, 403 | 404) || code == "NAME_UNKNOWN" || code == "NAME_INVALID" {
        return Ok(None);
    }
    Err(registry_err(
        loc,
        module,
        status,
        http_error(status, &body, retry_after.as_deref()),
    ))
}

/// Go's `registryHTTPError.Error`: `<status> <text>`, then the server's detail when it adds
/// information, then any `Retry-After`.
fn http_error(status: u16, body: &[u8], retry_after: Option<&str>) -> String {
    let text = status_text(status);
    let mut s = format!("{status} {text}");
    let wire = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.pointer("/errors/0").cloned());
    // A structured OCI error: its message, else its code, unless it restates the status.
    let detail = if let Some(e) = wire {
        let msg = e.get("message").and_then(Value::as_str).unwrap_or("");
        let code = e
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .replace('_', " ")
            .to_lowercase();
        if !msg.is_empty() && !restates_status(msg, status) {
            msg.to_owned()
        } else if !restates_status(&code, status) {
            code
        } else {
            String::new()
        }
    } else {
        // Otherwise the body, when it reads as short plain text.
        let b = String::from_utf8(body.to_vec()).unwrap_or_default();
        let b = b.trim();
        if b.is_empty() || b.len() > 256 || b.starts_with('<') {
            String::new()
        } else {
            let f = b.split_whitespace().collect::<Vec<_>>().join(" ");
            if f.chars().any(char::is_control) || restates_status(&f, status) {
                String::new()
            } else {
                f
            }
        }
    };
    if !detail.is_empty() {
        s.push_str(": ");
        s.push_str(&detail);
    }
    if let Some(after) = retry_after.and_then(render_retry_after) {
        let _ = std::fmt::Write::write_fmt(&mut s, format_args!(" (retry after {after})"));
    }
    s
}

/// `retryAfter`: a Retry-After header as a duration (delta-seconds) or an RFC 3339 UTC time
/// (HTTP-date, as `http.ParseTime` reads it).
fn render_retry_after(v: &str) -> Option<String> {
    use cuecue_stdlib::time;
    let v = v.trim_matches([' ', '\t']);
    if v.is_empty() {
        return None;
    }
    if let Ok(secs) = v.parse::<i64>() {
        // `time.Duration(secs) * time.Second` wraps like Go's int64 arithmetic.
        return (secs > 0).then(|| time::format_duration(secs.wrapping_mul(time::SECOND)));
    }
    ["Mon, 02 Jan 2006 15:04:05 GMT", time::RFC850, time::ANSIC]
        .iter()
        .find_map(|layout| time::parse(layout, v).ok())
        .and_then(|t| time::format_string(time::RFC3339, &t).ok())
}

/// `restatesStatus`: `s` is only the status text, with or without the code.
fn restates_status(s: &str, status: u16) -> bool {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let s = norm(s);
    let text = norm(status_text(status));
    s == text || s == format!("{status}{text}")
}

/// Go's `http.StatusText` for the statuses registries answer with.
pub fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Request Entity Too Large",
        414 => "Request URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Requested Range Not Satisfiable",
        418 => "I'm a teapot",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// The message from an OCI error body, or the raw text.
fn wire_message(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            let e = v.pointer("/errors/0")?;
            let code = e.get("code").and_then(Value::as_str).unwrap_or("");
            let msg = e.get("message").and_then(Value::as_str).unwrap_or("");
            Some(format!(
                "{}: {msg}",
                code.to_ascii_lowercase().replace('_', " ")
            ))
        })
        .unwrap_or_else(|| {
            String::from_utf8_lossy(body)
                .trim()
                .chars()
                .take(500)
                .collect()
        })
}

/// Extracts the URL from `Link: <url>; rel="next"`.
fn parse_next_link(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, params) = part.trim().split_once(';')?;
        params.contains("rel=\"next\"").then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

const FORM: &str = "application/x-www-form-urlencoded";

/// A form body as `url.Values.Encode` writes it: sorted by key, query-escaped.
fn form_body(form: &[(&str, &str)]) -> String {
    let mut f = form.to_vec();
    f.sort_by_key(|&(k, _)| k);
    let enc: Vec<String> = f
        .iter()
        .map(|(k, v)| format!("{}={}", httplog::escape(k), httplog::escape(v)))
        .collect();
    enc.join("&")
}

fn query(url: &mut String, key: &str, val: &str) {
    use std::fmt::Write as _;
    url.push(if url.contains('?') { '&' } else { '?' });
    url.push_str(key);
    url.push('=');
    for b in val.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            url.push(b as char);
        } else {
            let _ = write!(url, "%{b:02X}");
        }
    }
}

enum Hasher {
    Sha256(Sha256),
    Sha512(Sha512),
}

/// Checks content against an OCI digest (`sha256:<hex>` or `sha512:<hex>`) and size.
pub(crate) struct Verifier {
    hasher: Hasher,
    want: String,
    what: String,
}

impl Verifier {
    pub(crate) fn new(digest: &str, what: &str) -> Result<Self> {
        let hasher = match digest.split_once(':') {
            Some(("sha256", h)) if h.len() == 64 => Hasher::Sha256(Sha256::new()),
            Some(("sha512", h)) if h.len() == 128 => Hasher::Sha512(Sha512::new()),
            _ => {
                return Err(Error::Digest {
                    what: what.to_owned(),
                    expected: digest.to_owned(),
                    actual: "unsupported digest".into(),
                });
            }
        };
        Ok(Verifier {
            hasher,
            want: digest.to_owned(),
            what: what.to_owned(),
        })
    }

    pub(crate) fn update(&mut self, b: &[u8]) {
        match &mut self.hasher {
            Hasher::Sha256(h) => h.update(b),
            Hasher::Sha512(h) => h.update(b),
        }
    }

    pub(crate) fn finish(self, got_size: u64, want_size: Option<u64>) -> Result<()> {
        let (alg, hex) = match self.hasher {
            Hasher::Sha256(h) => ("sha256", hex(&h.finalize())),
            Hasher::Sha512(h) => ("sha512", hex(&h.finalize())),
        };
        let got = format!("{alg}:{hex}");
        if let Some(w) = want_size
            && w != got_size
        {
            return Err(Error::Digest {
                what: self.what,
                expected: format!("{w} bytes"),
                actual: format!("{got_size} bytes"),
            });
        }
        if got != self.want {
            return Err(Error::Digest {
                what: self.what,
                expected: self.want,
                actual: got,
            });
        }
        Ok(())
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            use std::fmt::Write as _;
            let _ = write!(s, "{x:02x}");
            s
        })
}

pub(crate) fn sha256_digest(b: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(b)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    /// Go's `retryAfter` (`mod/modregistry/httperror.go`) on these header values (go1.27.4).
    #[test]
    fn retry_after_like_go() {
        let cases = [
            ("600", "10m0s"),
            ("1", "1s"),
            ("0", ""),
            ("-5", ""),
            ("+90", "1m30s"),
            ("86401", "24h0m1s"),
            ("10000000000", "-2346317h47m53.709551616s"),
            ("99999999999999999999", ""),
            ("Wed, 21 Oct 2026 07:28:00 GMT", "2026-10-21T07:28:00Z"),
            ("Wed, 21 Oct 2026 07:28:00.5 GMT", "2026-10-21T07:28:00Z"),
            ("Wednesday, 21-Oct-26 07:28:00 GMT", "2026-10-21T07:28:00Z"),
            ("Wednesday, 21-Oct-69 07:28:00 GMT", "1969-10-21T07:28:00Z"),
            ("Wed Oct  1 07:28:00 2026", "2026-10-01T07:28:00Z"),
            ("Wed, 21 Oct 2026 07:28:00 UTC", ""),
            ("tomorrow", ""),
        ];
        for (v, want) in cases {
            assert_eq!(render_retry_after(v).unwrap_or_default(), want, "{v}");
        }
        assert_eq!(
            http_error(
                429,
                b"rate limit exceeded",
                Some("Wed, 21 Oct 2026 07:28:00 GMT")
            ),
            "429 Too Many Requests: rate limit exceeded (retry after 2026-10-21T07:28:00Z)"
        );
    }

    #[test]
    fn verifier() {
        let d = sha256_digest(b"hello");
        let mut v = Verifier::new(&d, "x").unwrap();
        v.update(b"hello");
        v.finish(5, Some(5)).unwrap();
        let mut v = Verifier::new(&d, "x").unwrap();
        v.update(b"hellO");
        assert!(matches!(v.finish(5, Some(5)), Err(Error::Digest { .. })));
        let mut v = Verifier::new(&d, "x").unwrap();
        v.update(b"hello!");
        assert!(v.finish(6, Some(5)).is_err());
        assert!(Verifier::new("md5:abc", "x").is_err());
    }

    #[test]
    fn links_and_queries() {
        assert_eq!(
            parse_next_link(r#"</v2/x/tags/list?n=2&last=b>; rel="next""#).as_deref(),
            Some("/v2/x/tags/list?n=2&last=b")
        );
        assert_eq!(parse_next_link(r#"<a>; rel="prev""#), None);
        let mut u = "https://a/token".to_owned();
        query(&mut u, "scope", "repository:a/b:pull");
        query(&mut u, "service", "r e");
        assert_eq!(
            u,
            "https://a/token?scope=repository%3Aa%2Fb%3Apull&service=r%20e"
        );
        assert_eq!(
            wire_message(br#"{"errors":[{"code":"DENIED","message":"no"}]}"#),
            "denied: no"
        );
    }
}
