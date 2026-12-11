//! The HTTP side of the registry: a minimal HTTP/1.1 server answering the OCI distribution
//! endpoints (Go's `ociserver` over `ocimem`), the `auth.json` gate and its token server.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use regex::Regex;
use serde_json::json;

use super::modules::{Registry, Repo};

/// An OCI error: wire code, message and HTTP status (`ociregistry.MarshalError`).
pub(super) struct OciError {
    code: String,
    message: String,
}

impl OciError {
    pub(super) fn new(code: &str, message: impl Into<String>) -> Self {
        OciError {
            code: code.to_owned(),
            message: message.into(),
        }
    }

    /// `errorStatuses`, else the status an HTTP-only error carries, else 500.
    fn status(&self) -> u16 {
        match self.code.as_str() {
            "BLOB_UNKNOWN"
            | "BLOB_UPLOAD_UNKNOWN"
            | "MANIFEST_BLOB_UNKNOWN"
            | "MANIFEST_UNKNOWN"
            | "NAME_UNKNOWN"
            | "PAGE_NOT_FOUND" => 404,
            "DIGEST_INVALID" | "MANIFEST_INVALID" | "NAME_INVALID" | "SIZE_INVALID"
            | "UNSUPPORTED" | "BAD_REQUEST" => 400,
            "BLOB_UPLOAD_INVALID" | "RANGE_INVALID" => 416,
            "UNAUTHORIZED" => 401,
            "DENIED" => 403,
            "METHOD_NOT_ALLOWED" => 405,
            "TOOMANYREQUESTS" => 429,
            _ => 500,
        }
    }

    /// The JSON body. Errors carrying only an HTTP status have code `UNKNOWN`.
    fn body(&self) -> Vec<u8> {
        let code = match self.code.as_str() {
            "PAGE_NOT_FOUND" | "BAD_REQUEST" | "METHOD_NOT_ALLOWED" | "" => "UNKNOWN",
            c => c,
        };
        let mut e = serde_json::Map::new();
        e.insert("code".into(), code.into());
        if !self.message.is_empty() {
            e.insert("message".into(), self.message.clone().into());
        }
        serde_json::to_vec(&json!({ "errors": [e] })).unwrap_or_default()
    }
}

fn manifest_unknown() -> OciError {
    OciError::new("MANIFEST_UNKNOWN", "manifest unknown to registry")
}
fn name_unknown() -> OciError {
    OciError::new("NAME_UNKNOWN", "repository name not known to registry")
}
fn name_invalid() -> OciError {
    OciError::new("NAME_INVALID", "invalid repository name")
}
fn unauthorized(detail: &str) -> OciError {
    OciError::new(
        "UNAUTHORIZED",
        if detail.is_empty() {
            "authentication required".to_owned()
        } else {
            format!("authentication required: {detail}")
        },
    )
}
fn denied() -> OciError {
    OciError::new("DENIED", "requested access to the resource is denied")
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn ok() -> Self {
        Response {
            status: 200,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.to_owned(), v.into()));
        self
    }

    fn error(e: &OciError) -> Self {
        Response {
            status: e.status(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: e.body(),
        }
    }

    /// `http.Error`.
    fn text(status: u16, msg: &str) -> Self {
        Response {
            status,
            headers: vec![
                ("Content-Type".into(), "text/plain; charset=utf-8".into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
            ],
            body: format!("{msg}\n").into_bytes(),
        }
    }
}

const REGISTRY_AUTH_TOKEN: &str = "ok-token-for-registrytest";
const REGISTRY_UNAUTH_TOKEN: &str = "unauth-token-for-registrytest";

/// A running registry (and token server, when its auth config asks for one).
pub(crate) struct Server {
    pub(crate) host: String,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    addrs: Vec<String>,
}

impl Server {
    pub(super) fn start(reg: Registry, gzip: bool) -> Result<Self, String> {
        let mut s = Server {
            host: String::new(),
            stop: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
            addrs: Vec::new(),
        };
        let token_url = if reg.auth.as_ref().is_some_and(|a| a.use_token_server) {
            let host = s.listen(Arc::new(token_handler))?;
            Some(format!("http://{host}"))
        } else {
            None
        };
        let www_auth = token_url.map(|u| format!("Bearer realm={u:?},service=registrytest"));
        let reg = Arc::new(Mutex::new(reg));
        s.host = s.listen(Arc::new(move |req: &Request| {
            let mut resp = serve(
                &mut reg.lock().unwrap_or_else(PoisonError::into_inner),
                www_auth.as_deref(),
                req,
            );
            if gzip
                && req
                    .header("Accept-Encoding")
                    .is_some_and(|a| a.contains("gzip"))
            {
                let mut z =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                let _ = z.write_all(&resp.body);
                resp.body = z.finish().unwrap_or_default();
                resp.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("Content-Length"));
                resp.headers
                    .push(("Content-Encoding".into(), "gzip".into()));
            }
            resp
        }))?;
        Ok(s)
    }

    /// `newMockRegistryOauth`: the OAuth 2.0 device flow endpoints `cue login` uses, behaving as
    /// `mode` says. `Err(None)` for an unknown mode.
    pub(crate) fn oauth(mode: &str) -> Result<Self, Option<String>> {
        const USER_CODE: &str = "user-code";
        const DEVICE_CODE: &str = "device-code-longer-string";
        let known = [
            "device-code-not-found",
            "device-code-method-not-allowed",
            "device-code-expired",
            "pending-forever",
            "pending-success",
            "immediate-success",
        ];
        if !known.contains(&mode) {
            return Err(None);
        }
        let mode = mode.to_owned();
        let token_requests = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut s = Server {
            host: String::new(),
            stop: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
            addrs: Vec::new(),
        };
        let json_resp = |status: u16, v: serde_json::Value| Response {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: v.to_string().into_bytes(),
        };
        s.host = s
            .listen(Arc::new(move |req: &Request| match req.path.as_str() {
                "/login/device/code" => match mode.as_str() {
                    "device-code-not-found" => Response::text(404, "404 page not found"),
                    "device-code-method-not-allowed" => {
                        Response::text(405, "405 method not allowed")
                    }
                    _ => {
                        let base = format!("http://{}", req.header("Host").unwrap_or(""));
                        json_resp(
                            200,
                            json!({
                                "device_code": DEVICE_CODE,
                                "user_code": USER_CODE,
                                "verification_uri": format!("{base}/login/device"),
                                "verification_uri_complete": format!("{base}/login/device?user_code={USER_CODE}"),
                                "expires_in": 60,
                                "interval": 5,
                            }),
                        )
                    }
                },
                "/login/oauth/token" => {
                    let form = String::from_utf8_lossy(&req.body).into_owned();
                    let code = form.split('&').find_map(|kv| kv.strip_prefix("device_code="));
                    let err = |c: &str| json_resp(400, json!({ "error": c }));
                    if code != Some(DEVICE_CODE) {
                        return err("access_denied");
                    }
                    let n = token_requests.fetch_add(1, Ordering::SeqCst);
                    match mode.as_str() {
                        "device-code-expired" => err("expired_token"),
                        "pending-forever" => err("authorization_pending"),
                        "pending-success" if n == 0 => err("authorization_pending"),
                        _ => json_resp(
                            200,
                            json!({
                                "access_token": "secret-access-token",
                                "token_type": "Bearer",
                                "expires_in": 3600,
                            }),
                        ),
                    }
                }
                _ => Response::text(404, "404 page not found"),
            }))
            .map_err(Some)?;
        Ok(s)
    }

    fn listen(
        &mut self,
        h: Arc<dyn Fn(&Request) -> Response + Send + Sync>,
    ) -> Result<String, String> {
        let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let addr = l.local_addr().map_err(|e| e.to_string())?.to_string();
        let stop = self.stop.clone();
        self.threads.push(std::thread::spawn(move || {
            for conn in l.incoming() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let h = h.clone();
                std::thread::spawn(move || {
                    let _ = handle_conn(conn, &*h);
                });
            }
        }));
        self.addrs.push(addr.clone());
        Ok(addr)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for a in &self.addrs {
            // Wake the accept loop so it sees the stop flag.
            let _ = TcpStream::connect(a);
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Serves HTTP/1.1 requests on one connection until the client closes it.
fn handle_conn(conn: TcpStream, handler: &dyn Fn(&Request) -> Response) -> std::io::Result<()> {
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut writer = conn;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut parts = line.split_whitespace();
        let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
            return Ok(());
        };
        let (method, target) = (method.to_owned(), target.to_owned());
        let mut headers = Vec::new();
        loop {
            let mut l = String::new();
            if reader.read_line(&mut l)? == 0 {
                return Ok(());
            }
            let l = l.trim_end();
            if l.is_empty() {
                break;
            }
            if let Some((k, v)) = l.split_once(':') {
                headers.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
        let len = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(0);
        let chunked = headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("Transfer-Encoding") && v.eq_ignore_ascii_case("chunked")
        });
        let body = if chunked {
            read_chunked(&mut reader)?
        } else {
            let mut body = vec![0; len];
            reader.read_exact(&mut body)?;
            body
        };
        let (path, raw_query) = target.split_once('?').unwrap_or((&target, ""));
        let req = Request {
            method,
            path: percent_decode(path),
            query: raw_query
                .split('&')
                .filter(|s| !s.is_empty())
                .map(|kv| {
                    let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                    (percent_decode(k), percent_decode(v))
                })
                .collect(),
            headers,
            body,
        };
        let resp = handler(&req);
        let mut out = format!("HTTP/1.1 {} {}\r\n", resp.status, status_text(resp.status));
        let mut has_len = false;
        for (k, v) in &resp.headers {
            has_len |= k.eq_ignore_ascii_case("Content-Length");
            let _ = write!(out, "{k}: {v}\r\n");
        }
        if !has_len {
            let _ = write!(out, "Content-Length: {}\r\n", resp.body.len());
        }
        out.push_str("\r\n");
        writer.write_all(out.as_bytes())?;
        if req.method != "HEAD" {
            writer.write_all(&resp.body)?;
        }
        writer.flush()?;
    }
}

/// A `Transfer-Encoding: chunked` request body (the client sends a body-less POST that way).
fn read_chunked(reader: &mut impl BufRead) -> std::io::Result<Vec<u8>> {
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk");
    let mut body = Vec::new();
    loop {
        let mut size = String::new();
        reader.read_line(&mut size)?;
        let size = size.trim_end();
        let hex = size.split_once(';').map_or(size, |(h, _)| h);
        let n = usize::from_str_radix(hex, 16).map_err(|_| bad())?;
        if n == 0 {
            // Trailers, then the blank line.
            loop {
                let mut l = String::new();
                if reader.read_line(&mut l)? == 0 || l.trim_end().is_empty() {
                    return Ok(body);
                }
            }
        }
        let start = body.len();
        body.resize(start + n, 0);
        reader.read_exact(&mut body[start..])?;
        let mut crlf = [0; 2];
        reader.read_exact(&mut crlf)?;
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(x) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(x);
            i += 3;
            continue;
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn status_text(s: u16) -> &'static str {
    match s {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        405 => "Method Not Allowed",
        416 => "Requested Range Not Satisfiable",
        429 => "Too Many Requests",
        _ => "Internal Server Error",
    }
}

/// `modregistrytest.tokenHandler`.
fn token_handler(req: &Request) -> Response {
    if req.method != "POST" {
        return Response::text(405, "only POST supported");
    }
    let form: HashMap<String, String> = String::from_utf8_lossy(&req.body)
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (percent_decode(k), percent_decode(v)))
        .collect();
    let get = |k: &str| form.get(k).map_or("", String::as_str);
    if get("service") != "registrytest" {
        return Response::text(400, "invalid service");
    }
    if get("grant_type") != "refresh_token" {
        return Response::text(400, "invalid grant type");
    }
    let rt = get("refresh_token");
    if rt != "registrytest-refresh" {
        return Response::text(403, &format!("invalid refresh token {rt:?}"));
    }
    let mut r = Response::ok().header("Content-Type", "application/json");
    r.body = format!(r#"{{"token":"{REGISTRY_AUTH_TOKEN}"}}"#).into_bytes();
    r
}

/// `registryHandler.ServeHTTP`: the auth gate, then the OCI server.
fn serve(reg: &mut Registry, www_auth: Option<&str>, req: &Request) -> Response {
    let Some(auth) = &reg.auth else {
        return oci(reg, req);
    };
    let Some(www_auth) = www_auth else {
        // Direct auth.
        let Some(h) = req.header("Authorization") else {
            let scheme = if auth.bearer_token.is_empty() {
                "Basic"
            } else {
                "Bearer"
            };
            return Response::error(&unauthorized("no credentials"))
                .header("Www-Authenticate", format!("{scheme} service=registry"));
        };
        if auth.bearer_token.is_empty() {
            if basic_auth(h) != Some((auth.username.clone(), auth.password.clone())) {
                return Response::error(&unauthorized("invalid user-password credentials"));
            }
        } else if h.strip_prefix("Bearer ") != Some(auth.bearer_token.as_str()) {
            return Response::error(&unauthorized("invalid bearer credentials"));
        }
        return oci(reg, req);
    };
    let token_err = |e: &OciError| {
        let r = Response::error(e);
        if e.status() == 401 {
            r.header("Www-Authenticate", www_auth)
        } else {
            r
        }
    };
    match req.header("Authorization").and_then(|h| h.split_once(' ')) {
        Some(("Bearer", REGISTRY_AUTH_TOKEN)) => {
            let r = oci(reg, req);
            if r.status == 401 {
                r.header("Www-Authenticate", www_auth)
            } else {
                r
            }
        }
        Some(("Bearer", REGISTRY_UNAUTH_TOKEN)) => Response::error(&denied()),
        _ => token_err(&unauthorized("")),
    }
}

fn basic_auth(h: &str) -> Option<(String, String)> {
    use base64::Engine as _;
    let enc = h.strip_prefix("Basic ")?;
    let dec = base64::engine::general_purpose::STANDARD.decode(enc).ok()?;
    let s = String::from_utf8(dec).ok()?;
    let (u, p) = s.split_once(':')?;
    Some((u.to_owned(), p.to_owned()))
}

fn repo_pat() -> Regex {
    let comp = r"[a-z0-9]+(?:(?:[._]|__|[-]+)[a-z0-9]+)*";
    Regex::new(&format!("^{comp}(?:/{comp})*$")).expect("regex")
}

fn valid_digest(d: &str) -> bool {
    d.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

fn valid_tag(t: &str) -> bool {
    let b = t.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

/// `ociserver` over `ocifilter.AccessChecker(ocifilter.ReadOnly(ocimem))`, or over a writable
/// `ocimem` (`memregistry`), or over a backend failing every call (`memregistry -error`).
fn oci(reg: &mut Registry, req: &Request) -> Response {
    let ping = req.path == "/v2" || req.path == "/v2/";
    let res = match &reg.fail_with {
        Some(e) if !ping => Err(OciError::new(&e.0, e.1.clone())),
        _ => match write_result(reg, req) {
            Some(r) => r,
            None => oci_result(reg, req),
        },
    };
    match res {
        Ok(r) => r,
        Err(e) => {
            let r = Response::error(&e);
            if req.path.trim_end_matches('/') == "/v2"
                || e.code == "NAME_UNKNOWN" && !req.path.starts_with("/v2/")
            {
                r.header("Docker-Distribution-API-Version", "registry/2.0")
            } else {
                r
            }
        }
    }
}

/// `ocifilter.AccessChecker`: whether the auth config's ACL lets `repo` through.
fn acl(reg: &Registry, repo: &str) -> Result<(), OciError> {
    if let Some(auth) = &reg.auth
        && let Some((allow, deny)) = &auth.acl
    {
        let ok = allow.iter().any(|r| r.is_match(repo)) && !deny.iter().any(|r| r.is_match(repo));
        if !ok {
            return Err(if auth.use_401_instead_of_403 {
                unauthorized("")
            } else {
                denied()
            });
        }
    }
    Ok(())
}

/// The write side of `ociserver` over `ocimem` with immutable tags: blob uploads (single POST,
/// or POST then PATCH/PUT) and manifest pushes. `None` when the request is not a write, or the
/// registry is read-only.
fn write_result(reg: &mut Registry, req: &Request) -> Option<Result<Response, OciError>> {
    if reg.read_only {
        return None;
    }
    let path = req.path.strip_prefix("/v2/")?;
    let q = |k: &str| {
        req.query
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    if let Some((repo, id)) = path.split_once("/blobs/uploads/") {
        let repo = repo.to_owned();
        return Some(upload(reg, req, &repo, id, q("digest")));
    }
    if req.method != "PUT" {
        return None;
    }
    let (repo, reference) = path.rsplit_once("/manifests/")?;
    let (repo, reference) = (repo.to_owned(), reference.to_owned());
    Some(push_manifest(reg, req, &repo, &reference))
}

fn upload(
    reg: &mut Registry,
    req: &Request,
    repo: &str,
    id: &str,
    digest: Option<&str>,
) -> Result<Response, OciError> {
    if !repo_pat().is_match(repo) {
        return Err(name_invalid());
    }
    acl(reg, repo)?;
    let location = |id: &str| format!("/v2/{repo}/blobs/uploads/{id}");
    match (req.method.as_str(), id) {
        ("POST", "") => {
            if let Some(d) = digest {
                // Single-POST upload.
                let d = d.to_owned();
                return put_blob(reg, repo, &d, req.body.clone());
            }
            reg.upload_count += 1;
            let id = reg.upload_count.to_string();
            reg.uploads
                .insert(id.clone(), (repo.to_owned(), Vec::new()));
            Ok(Response {
                status: 202,
                ..Response::ok()
            }
            .header("Location", location(&id))
            .header("Range", "0-0")
            .header("OCI-Chunk-Min-Length", "0"))
        }
        ("PATCH" | "PUT", id) if !id.is_empty() => {
            let data = reg
                .uploads
                .get_mut(id)
                .filter(|(r, _)| r == repo)
                .map(|(_, d)| d)
                .ok_or_else(|| {
                    OciError::new("BLOB_UPLOAD_UNKNOWN", "blob upload unknown to registry")
                })?;
            data.extend_from_slice(&req.body);
            if req.method == "PATCH" {
                let n = data.len();
                return Ok(Response {
                    status: 202,
                    ..Response::ok()
                }
                .header("Location", location(id))
                .header("Range", format!("0-{}", n.saturating_sub(1))));
            }
            let (_, data) = reg.uploads.remove(id).unwrap_or_default();
            let d = digest.unwrap_or_default().to_owned();
            put_blob(reg, repo, &d, data)
        }
        _ => Err(OciError::new(
            "METHOD_NOT_ALLOWED",
            "405 Method Not Allowed: method not allowed",
        )),
    }
}

/// `ocimem.PushBlob`: stores `data` if it has digest `d`.
fn put_blob(reg: &mut Registry, repo: &str, d: &str, data: Vec<u8>) -> Result<Response, OciError> {
    if !valid_digest(d) || super::modules::digest(&data) != d {
        return Err(OciError::new(
            "DIGEST_INVALID",
            "provided digest did not match uploaded content",
        ));
    }
    reg.repos
        .entry(repo.to_owned())
        .or_default()
        .blobs
        .insert(d.to_owned(), ("application/octet-stream".to_owned(), data));
    Ok(Response {
        status: 201,
        ..Response::ok()
    }
    .header("Location", format!("/v2/{repo}/blobs/{d}"))
    .header("Docker-Content-Digest", d))
}

/// `handleManifestPut` over `ocimem.PushManifest` with immutable tags.
fn push_manifest(
    reg: &mut Registry,
    req: &Request,
    repo: &str,
    reference: &str,
) -> Result<Response, OciError> {
    if !repo_pat().is_match(repo) {
        return Err(name_invalid());
    }
    acl(reg, repo)?;
    let media_type = req
        .header("Content-Type")
        .unwrap_or("application/octet-stream")
        .to_owned();
    let data = req.body.clone();
    let d = super::modules::digest(&data);
    let tag = if valid_digest(reference) {
        if reference != d {
            return Err(OciError::new(
                "DIGEST_INVALID",
                "provided digest did not match uploaded content",
            ));
        }
        None
    } else if valid_tag(reference) {
        Some(reference.to_owned())
    } else {
        return Err(OciError::new(
            "PAGE_NOT_FOUND",
            "404 Not Found: page not found",
        ));
    };
    let r = reg.repos.entry(repo.to_owned()).or_default();
    if let Some(t) = &tag
        && let Some(cur) = r.tags.get(t)
    {
        if *cur != d {
            return Err(OciError::new(
                "DENIED",
                "requested access to the resource is denied: cannot overwrite tag",
            ));
        }
        if r.manifests
            .get(cur)
            .is_some_and(|(mt, _)| *mt != media_type)
        {
            return Err(OciError::new(
                "DENIED",
                "requested access to the resource is denied: mismatched media type",
            ));
        }
    } else {
        // `checkManifestReferences`: the config and layers must already be there.
        let v: serde_json::Value = serde_json::from_slice(&data)
            .map_err(|e| OciError::new("", format!("invalid manifest: {e}")))?;
        let mut refs = vec![("config".to_owned(), v.get("config").cloned())];
        for (i, l) in v
            .get("layers")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            refs.push((format!("layers[{i}]"), Some(l.clone())));
        }
        for (name, desc) in refs {
            let Some(desc) = desc else { continue };
            let bd = desc
                .get("digest")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if !r.blobs.contains_key(bd) {
                return Err(OciError::new(
                    "",
                    format!("invalid manifest: blob for {name} not found"),
                ));
            }
        }
        r.manifests.insert(d.clone(), (media_type, data));
        if let Some(t) = tag {
            r.tags.insert(t, d.clone());
        }
    }
    Ok(Response {
        status: 201,
        ..Response::ok()
    }
    .header("Location", format!("/v2/{repo}/manifests/{d}"))
    .header("Docker-Content-Digest", d))
}

fn oci_result(reg: &Registry, req: &Request) -> Result<Response, OciError> {
    let method = req.method.as_str();
    let not_allowed = || {
        OciError::new(
            "METHOD_NOT_ALLOWED",
            "405 Method Not Allowed: method not allowed",
        )
    };
    let not_found = || OciError::new("PAGE_NOT_FOUND", "404 Not Found: page not found");
    if req.path == "/v2" || req.path == "/v2/" {
        return Ok(Response::ok().header("Docker-Distribution-API-Version", "registry/2.0"));
    }
    let Some(path) = req.path.strip_prefix("/v2/") else {
        return Err(OciError::new("NAME_UNKNOWN", "unknown URL path"));
    };
    let (path, last) = path.rsplit_once('/').ok_or_else(not_found)?;
    let (repo_name, kind) = path.rsplit_once('/').ok_or_else(not_found)?;
    let check_repo = || {
        if repo_pat().is_match(repo_name) {
            Ok(())
        } else {
            Err(name_invalid())
        }
    };
    // `ocifilter.AccessChecker`.
    let access = || -> Result<&Repo, OciError> {
        acl(reg, repo_name)?;
        reg.repos.get(repo_name).ok_or_else(name_unknown)
    };
    match kind {
        "blobs" => {
            if !valid_digest(last) {
                return Err(OciError::new("DIGEST_INVALID", "badly formed digest"));
            }
            check_repo()?;
            if !matches!(method, "GET" | "HEAD") {
                return Err(not_allowed());
            }
            let (mt, b) = access()?
                .blobs
                .get(last)
                .ok_or_else(|| OciError::new("BLOB_UNKNOWN", "blob unknown to registry"))?;
            let mut r = Response::ok()
                .header("Content-Length", b.len().to_string())
                .header("Docker-Content-Digest", last);
            if method == "GET" {
                r = r.header("Content-Type", mt.as_str());
                r.body.clone_from(b);
            } else {
                r = r.header("Accept-Ranges", "bytes");
            }
            Ok(r)
        }
        "manifests" => {
            check_repo()?;
            let (is_digest, is_tag) = (valid_digest(last), valid_tag(last));
            if !is_digest && !is_tag {
                return Err(not_found());
            }
            if !matches!(method, "GET" | "HEAD") {
                return Err(not_allowed());
            }
            let repo = access()?;
            let d = if is_digest {
                last.to_owned()
            } else {
                repo.tags.get(last).cloned().ok_or_else(manifest_unknown)?
            };
            let (mt, b) = repo.manifests.get(&d).ok_or_else(manifest_unknown)?;
            let mut r = Response::ok()
                .header("Docker-Content-Digest", d.as_str())
                .header("Content-Type", mt.as_str())
                .header("Content-Length", b.len().to_string());
            r.body.clone_from(b);
            Ok(r)
        }
        "tags" if last == "list" => {
            let mut n: i64 = -1;
            let mut after = String::new();
            for (k, v) in &req.query {
                match k.as_str() {
                    "n" if n == -1 => {
                        n = v.parse().map_err(|_| {
                            OciError::new(
                                "BAD_REQUEST",
                                "400 Bad Request: query parameter n is not a valid integer",
                            )
                        })?;
                    }
                    "last" if after.is_empty() => after.clone_from(v),
                    _ => {}
                }
            }
            if method != "GET" {
                return Err(not_allowed());
            }
            check_repo()?;
            let mut tags = Vec::new();
            let mut link = None;
            if n != 0 {
                let repo = access()?;
                for t in repo.tags.keys().filter(|t| after.as_str() < t.as_str()) {
                    if n > 0 && i64::try_from(tags.len()).unwrap_or(i64::MAX) >= n {
                        link = Some(format!(
                            "<{}?last={}&n={n}>;rel=\"next\"",
                            req.path,
                            tags.last().map_or("", |s: &String| s.as_str())
                        ));
                        break;
                    }
                    tags.push(t.clone());
                }
            }
            let msg =
                serde_json::to_vec(&json!({"name": repo_name, "tags": tags})).unwrap_or_default();
            let mut r = Response::ok();
            if let Some(l) = link {
                r = r.header("Link", l);
            }
            r = r.header("Content-Length", msg.len().to_string());
            r.body = msg;
            Ok(r)
        }
        _ => Err(not_found()),
    }
}
