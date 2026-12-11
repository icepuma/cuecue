//! The HTTP side of the test registry: `cuecue_registry::server` behind the `auth.json` gate
//! and its token server, and the OAuth device-flow mock.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use cuecue_registry::server::{self as http, OciError, Request, Response, percent_decode};
use serde_json::json;

use super::modules::Registry;

pub(super) fn unauthorized(detail: &str) -> OciError {
    OciError::new(
        "UNAUTHORIZED",
        if detail.is_empty() {
            "authentication required".to_owned()
        } else {
            format!("authentication required: {detail}")
        },
    )
}
pub(super) fn denied() -> OciError {
    OciError::new("DENIED", "requested access to the resource is denied")
}

const REGISTRY_AUTH_TOKEN: &str = "ok-token-for-registrytest";
const REGISTRY_UNAUTH_TOKEN: &str = "unauth-token-for-registrytest";

/// A running registry (and token server, when its auth config asks for one).
pub(crate) struct Server {
    pub(crate) host: String,
    listeners: Vec<http::Server>,
}

impl Server {
    pub(super) fn start(reg: Registry, gzip: bool) -> Result<Self, String> {
        let mut s = Server {
            host: String::new(),
            listeners: Vec::new(),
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
            listeners: Vec::new(),
        };
        let json_resp = |status: u16, v: serde_json::Value| Response {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: v.to_string().into_bytes(),
            trailers: Vec::new(),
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

    fn listen(&mut self, h: http::Handler) -> Result<String, String> {
        let l = http::Server::listen("127.0.0.1:0", h).map_err(|e| e.to_string())?;
        let addr = l.addr().to_string();
        self.listeners.push(l);
        Ok(addr)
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
        return reg.mem.serve(req);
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
        return reg.mem.serve(req);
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
            let r = reg.mem.serve(req);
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
