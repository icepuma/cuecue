//! `CUE_DEBUG=http`: every registry HTTP request and response logged to stderr as a JSON line,
//! as Go's `internal/httplog` transport does through `slog.NewJSONHandler(os.Stderr, nil)`.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicI64, Ordering};

use base64::Engine as _;
use ureq::Body;
use ureq::http::{HeaderMap, Response};

use crate::config::Env;

/// `httplog.DefaultMaxBodySize`: logged bodies are cut to this many bytes.
const MAX_BODY: usize = 1024;

/// Query parameters the OCI protocol sends and the log may show (`cmd/cue`'s
/// `paramAllowlist`); any other value is `REDACTED`.
const ALLOWED_PARAMS: &[&str] = &["scope", "service", "mount", "from", "digest", "n", "last"];

static SEQ: AtomicI64 = AtomicI64::new(0);

/// Go's `cuedebug.Flags.HTTP` from `CUE_DEBUG`: comma-separated `name[=bool]` flags.
pub(crate) fn enabled(env: &Env) -> bool {
    env.get("CUE_DEBUG")
        .unwrap_or_default()
        .split(',')
        .fold(false, |on, f| match f.split_once('=') {
            Some((k, v)) if k.eq_ignore_ascii_case("http") => {
                matches!(v, "1" | "t" | "T" | "true" | "TRUE" | "True")
            }
            None if f.eq_ignore_ascii_case("http") => true,
            _ => on,
        })
}

/// `cueversion.UserAgent("cmd/cue")`. There is no Go runtime, so its version reads `none`.
pub(crate) fn user_agent() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        a => a,
    };
    let v = crate::LANGUAGE_VERSION;
    format!("Cue/{v} (cmd/cue; lang {v}) Go/none ({os}/{arch})")
}

/// One logged exchange: the request is logged when created, the response by [`Self::response`].
pub(crate) struct Exchange {
    id: i64,
    method: String,
    url: String,
    redact_response: Option<String>,
}

impl Exchange {
    /// Logs `http client->`.
    pub(crate) fn request(
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        redact: Option<(&str, &str)>,
    ) -> Self {
        let id = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        let url = redacted_url(url);
        let mut info = format!(
            "{{\"id\":{id},\"method\":{},\"url\":{},\"contentLength\":{},\"header\":{}",
            json(method),
            json(&url),
            body.map_or(0, <[u8]>::len),
            header_json(
                headers
                    .iter()
                    .map(|&(k, v)| (canonical(k), redact_auth(k, v)))
            ),
        );
        if let Some(b) = body {
            body_json(&mut info, b, false, redact.map(|r| r.0));
        }
        info.push('}');
        emit("http client->", &info);
        Exchange {
            id,
            method: method.to_owned(),
            url,
            redact_response: redact.map(|r| r.1.to_owned()),
        }
    }

    /// Logs `http client<-` for a failed round trip.
    pub(crate) fn error(&self, err: &str) {
        let info = format!(
            "{{\"id\":{},\"method\":{},\"url\":{},\"error\":{}}}",
            self.id,
            json(&self.method),
            json(&self.url),
            json(err)
        );
        emit("http client<-", &info);
    }

    /// Logs `http client<-` with up to [`MAX_BODY`] bytes of the body, which the returned
    /// response still yields in full.
    pub(crate) fn response(&self, resp: Response<Body>) -> Response<Body> {
        let mut info = format!(
            "{{\"id\":{},\"method\":{},\"url\":{},\"statusCode\":{},\"header\":{}",
            self.id,
            json(&self.method),
            json(&self.url),
            resp.status().as_u16(),
            header_json(response_headers(resp.headers())),
        );
        let resp = if let Some(reason) = &self.redact_response {
            let _ = write!(info, ",\"bodyRedactedBecause\":{}", json(reason));
            resp
        } else {
            let (parts, body) = resp.into_parts();
            let mut b = Body::builder();
            if let Some(m) = body.mime_type() {
                b = b.mime_type(m);
            }
            if let Some(c) = body.charset() {
                b = b.charset(c);
            }
            let mut remaining = body.into_reader();
            let mut head = Vec::new();
            let read = (&mut remaining)
                .take(MAX_BODY as u64 + 1)
                .read_to_end(&mut head);
            let truncated = read.is_err() || head.len() > MAX_BODY;
            body_json(
                &mut info,
                &head[..head.len().min(MAX_BODY)],
                truncated,
                None,
            );
            let body = b.reader(std::io::Cursor::new(head).chain(remaining));
            Response::from_parts(parts, body)
        };
        info.push('}');
        emit("http client<-", &info);
        resp
    }
}

fn emit(msg: &str, info: &str) {
    let line = format!(
        "{{\"time\":{},\"level\":\"INFO\",\"msg\":{},\"info\":{info}}}\n",
        json(&now()),
        json(msg)
    );
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

/// slog's time: RFC 3339 with milliseconds.
// ponytail: UTC, where slog uses the local zone (same instant); add a zone lookup if a
// consumer compares the text.
fn now() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = crate::auth::format_rfc3339(i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let base = secs.strip_suffix('Z').unwrap_or(&secs);
    format!("{base}.{:03}Z", d.subsec_millis())
}

/// The `BodyData` fields: `body` (UTF-8) or `body64`, `bodyRedactedBecause`, `bodyTruncated`.
fn body_json(info: &mut String, data: &[u8], truncated: bool, redact: Option<&str>) {
    if let Some(r) = redact {
        let _ = write!(info, ",\"bodyRedactedBecause\":{}", json(r));
        return;
    }
    match std::str::from_utf8(data) {
        Ok("") => {}
        Ok(s) => {
            let _ = write!(info, ",\"body\":{}", json(s));
        }
        Err(_) => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(data);
            let _ = write!(info, ",\"body64\":{}", json(&b64));
        }
    }
    if truncated {
        info.push_str(",\"bodyTruncated\":true");
    }
}

/// `redactAuthorization`.
fn redact_auth(k: &str, v: &str) -> String {
    if !k.eq_ignore_ascii_case("authorization") {
        return v.to_owned();
    }
    match v.split_once(' ') {
        Some((kind @ ("Basic" | "Bearer"), _)) => format!("{kind} REDACTED"),
        _ => "REDACTED".into(),
    }
}

/// Response headers as Go's `http.Header` holds them (`Transfer-Encoding` is not one).
fn response_headers(h: &HeaderMap) -> impl Iterator<Item = (String, String)> + '_ {
    h.iter()
        .filter(|(k, _)| k.as_str() != "transfer-encoding")
        .map(|(k, v)| {
            (
                canonical(k.as_str()),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
}

/// A JSON `http.Header`: keys sorted, each with its values in order.
fn header_json(h: impl Iterator<Item = (String, String)>) -> String {
    let mut m = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (k, v) in h {
        m.entry(k).or_default().push(v);
    }
    let fields: Vec<String> = m
        .iter()
        .map(|(k, vs)| {
            let vs: Vec<String> = vs.iter().map(|v| json(v)).collect();
            format!("{}:[{}]", json(k), vs.join(","))
        })
        .collect();
    format!("{{{}}}", fields.join(","))
}

/// `textproto.CanonicalMIMEHeaderKey`.
fn canonical(k: &str) -> String {
    let mut upper = true;
    k.chars()
        .map(|c| {
            let c = if upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
            upper = c == '-';
            c
        })
        .collect()
}

/// `httplog.RedactedURL`: values of parameters outside [`ALLOWED_PARAMS`] become `REDACTED`,
/// and a changed query is re-encoded as `url.Values.Encode` does (sorted by key).
fn redacted_url(url: &str) -> String {
    let Some((base, q)) = url.split_once('?') else {
        return url.to_owned();
    };
    if q.is_empty() {
        return url.to_owned();
    }
    let mut params: Vec<(String, String)> = q
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (unescape(k), unescape(v))
        })
        .collect();
    if params
        .iter()
        .all(|(k, _)| ALLOWED_PARAMS.contains(&k.as_str()))
    {
        return url.to_owned();
    }
    for (k, v) in &mut params {
        if !ALLOWED_PARAMS.contains(&k.as_str()) {
            "REDACTED".clone_into(v);
        }
    }
    params.sort_by(|a, b| a.0.cmp(&b.0));
    let enc: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", escape(k), escape(v)))
        .collect();
    format!("{base}?{}", enc.join("&"))
}

/// `url.QueryUnescape`, leniently.
fn unescape(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.extend(u8::try_from(hi * 16 + lo));
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `url.QueryEscape`.
pub(crate) fn escape(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b' ' => o.push('+'),
            b if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) => o.push(b as char),
            b => {
                let _ = write!(o, "%{b:02X}");
            }
        }
    }
    o
}

/// A JSON string as slog writes it: `encoding/json` escaping without the HTML escapes.
fn json(s: &str) -> String {
    crate::publish::json_escape(s, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_and_keys() {
        assert_eq!(
            redacted_url("http://h/v2/x/tags/list?n=1000"),
            "http://h/v2/x/tags/list?n=1000"
        );
        assert_eq!(
            redacted_url("http://h/p?sig=a%2Fb&digest=sha256%3Aab"),
            "http://h/p?digest=sha256%3Aab&sig=REDACTED"
        );
        assert_eq!(canonical("content-range"), "Content-Range");
        assert_eq!(canonical("www-authenticate"), "Www-Authenticate");
        assert_eq!(
            redact_auth("Authorization", "Basic Zm9vOmJhcg=="),
            "Basic REDACTED"
        );
        assert_eq!(redact_auth("Authorization", "token"), "REDACTED");
    }
}
