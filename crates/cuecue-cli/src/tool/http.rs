//! `tool/http` (Go's `pkg/tool/http`): `Do` and the `Get`, `Post`, `Put` and `Delete`
//! built on it, and `Serve` (see `serve`).

use std::sync::Arc;
use std::time::Duration;

use cuecue::flow::{Data, Job, Runner, TaskContext, TaskError};
use cuecue::{Context, Value};

use super::go_quote;

mod mux;
mod serve;

pub(crate) use serve::{Serve, Shared, running, serve, services};

/// `http.Do`: an HTTP request and its response.
pub(super) struct Do;

/// Header names and values, in order (Go's `http.Header` as filled by `Add`).
type Header = Vec<(String, String)>;

impl Runner for Do {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let method = tc.string("method");
        let url = tc.string("url");
        let tc_err = tc.err();
        let mut body = Vec::new();
        let (mut header, mut trailer) = (Header::new(), Header::new());
        if let Some(obj) = ctx.lookup_field(task, "request") {
            if let Some(b) = ctx.lookup_field(obj, "body") {
                body = ctx.value_bytes(b)?;
            }
            header = parse_headers(ctx, obj, "header")?;
            trailer = parse_headers(ctx, obj, "trailer")?;
        }
        let tls = ctx.lookup_field(task, "tls");
        let mut ca_cert = None;
        if let Some(c) = tls.and_then(|t| ctx.lookup_field(t, "caCert")) {
            let pos = ctx.pos(c);
            ca_cert = Some(
                ctx.value_bytes(c)
                    .map_err(|e| e.wrapf(pos, "invalid bytes value"))?,
            );
        }
        let mut verify = true;
        if let Some(v) = tls.and_then(|t| ctx.lookup_field(t, "verify")) {
            let pos = ctx.pos(v);
            verify = ctx
                .value_bool(v)
                .map_err(|e| e.wrapf(pos, "invalid bool value"))?;
        }
        let mut timeout = None;
        if let Some(v) = ctx.lookup_field(task, "timeout") {
            let pos = ctx.pos(v);
            let s = ctx
                .value_string(v)
                .map_err(|e| e.wrapf(pos, "invalid string value"))?;
            let d =
                parse_duration(&s).map_err(|e| TaskError::new(e).wrapf(pos, "invalid timeout"))?;
            if d <= 0 {
                return Err(TaskError::at(
                    pos,
                    format!("timeout must be positive, found {}", go_quote(&s)),
                ));
            }
            timeout = Some(Duration::from_nanos(d.unsigned_abs()));
        }
        if let Some(e) = tc_err {
            return Err(e);
        }
        let mut follow = true;
        if let Some(v) = ctx.lookup_field(task, "followRedirects") {
            follow = ctx.value_bool(v)?;
        }
        let ca_pos = tls
            .and_then(|t| ctx.lookup_field(t, "caCert"))
            .and_then(|c| ctx.pos(c));
        let agent = agent(verify, ca_cert.as_deref(), timeout, follow)
            .map_err(|e| TaskError::new(e).wrapf(ca_pos, "invalid caCert"))?;
        Ok(Box::new(move || {
            send(&agent, &method, &url, body, &header, &trailer)
        }))
    }
}

/// Go's `parseHeaders`: the headers of field `label` of `obj`.
fn parse_headers(ctx: &mut Context, obj: Value, label: &str) -> Result<Header, TaskError> {
    let Some(m) = ctx.lookup_field(obj, label) else {
        return Ok(Header::new());
    };
    let mut h = Header::new();
    for (key, val) in ctx.value_fields(m)? {
        if let Ok(s) = ctx.value_string(val) {
            h.push((key, s));
            continue;
        }
        for e in ctx.value_list(val)? {
            let s = ctx.value_string(e)?;
            h.push((key.clone(), s));
        }
    }
    Ok(h)
}

/// The client Go's `Run` configures: TLS verification and roots, the timeout and whether
/// redirects are followed.
// ring is what cuecue-registry's client uses too (see there).
#[allow(deprecated)]
fn agent(
    verify: bool,
    ca_cert: Option<&[u8]>,
    timeout: Option<Duration>,
    follow: bool,
) -> Result<ureq::Agent, String> {
    let mut tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .disable_verification(!verify);
    if verify && let Some(pem) = ca_cert.filter(|c| !c.is_empty()) {
        let certs: Vec<_> = ureq::tls::parse_pem(pem)
            .filter_map(|i| match i {
                Ok(ureq::tls::PemItem::Certificate(c)) => Some(c),
                _ => None,
            })
            .collect();
        if certs.is_empty() {
            // Go's `caCertPool`.
            return Err("no certificates found in caCert".into());
        }
        tls = tls.root_certs(ureq::tls::RootCerts::new_with_certs(&certs));
    }
    Ok(ureq::Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(tls.build())
        .timeout_global(timeout)
        .max_redirects(if follow { 10 } else { 0 })
        .build()
        .new_agent())
}

/// Sends the request: the response as the task's result.
fn send(
    agent: &ureq::Agent,
    method: &str,
    url: &str,
    body: Vec<u8>,
    header: &Header,
    trailer: &Header,
) -> Result<Option<Data>, TaskError> {
    // Go's `url.Error`: the method as `Get`, then the quoted URL.
    let op = {
        let mut cs = method.chars();
        cs.next().map_or_else(String::new, |c| {
            c.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase()
        })
    };
    let fail = |e: String| TaskError::new(format!("{op} {}: {e}", go_quote(url)));
    let scheme = url.split_once(':').map_or("", |(s, _)| s);
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return Err(fail(format!(
            "unsupported protocol scheme {}",
            go_quote(scheme)
        )));
    }
    let mut req = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in header {
        req = req.header(k, v);
    }
    // Trailers are announced like Go does; ureq sends no trailer section itself.
    if !trailer.is_empty() {
        let mut names: Vec<&str> = trailer.iter().map(|(k, _)| k.as_str()).collect();
        names.dedup();
        req = req.header("Trailer", names.join(","));
    }
    let req = req.body(body).map_err(|e| fail(e.to_string()))?;
    let mut resp = agent.run(req).map_err(|e| fail(e.to_string()))?;
    let status = resp.status();
    let mut headers: Vec<(String, Data)> = Vec::new();
    for (k, v) in resp.headers() {
        let k = canonical_key(k.as_str());
        let v = Data::String(String::from_utf8_lossy(v.as_bytes()).into_owned());
        match headers.iter_mut().find(|(n, _)| *n == k) {
            Some((_, Data::List(vs))) => vs.push(v),
            _ => headers.push((k, Data::List(vec![v]))),
        }
    }
    let b = resp
        .body_mut()
        .with_config()
        .limit(u64::MAX)
        .read_to_vec()
        .map_err(|e| fail(e.to_string()))?;
    let reason = status.canonical_reason().unwrap_or("");
    let response = Data::Struct(vec![
        (
            "status".into(),
            Data::String(format!("{} {reason}", status.as_u16())),
        ),
        ("statusCode".into(), Data::Int(i64::from(status.as_u16()))),
        (
            "body".into(),
            Data::String(String::from_utf8_lossy(&b).into_owned()),
        ),
        ("header".into(), Data::Struct(headers)),
        ("trailer".into(), Data::Struct(Vec::new())),
    ]);
    Ok(Some(Data::Struct(vec![("response".into(), response)])))
}

/// Go's `http.CanonicalHeaderKey`: `content-type` as `Content-Type`.
fn canonical_key(k: &str) -> String {
    let mut out = String::with_capacity(k.len());
    let mut upper = true;
    for c in k.chars() {
        out.push(if upper {
            c.to_ascii_uppercase()
        } else {
            c.to_ascii_lowercase()
        });
        upper = c == '-';
    }
    out
}

/// Go's `time.ParseDuration`: nanoseconds.
fn parse_duration(s: &str) -> Result<i64, String> {
    let invalid = || format!("time: invalid duration {}", go_quote(s));
    let (neg, mut rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if rest == "0" {
        return Ok(0);
    }
    if rest.is_empty() {
        return Err(invalid());
    }
    let mut total: f64 = 0.0;
    while !rest.is_empty() {
        let n = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let num = &rest[..n];
        if num.is_empty() || num == "." {
            return Err(invalid());
        }
        let x: f64 = num.parse().map_err(|_| invalid())?;
        rest = &rest[n..];
        let u = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let unit = &rest[..u];
        if unit.is_empty() {
            return Err(format!("time: missing unit in duration {}", go_quote(s)));
        }
        let scale = match unit {
            "ns" => 1.0,
            "us" | "\u{b5}s" | "\u{3bc}s" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            _ => {
                return Err(format!(
                    "time: unknown unit {} in duration {}",
                    go_quote(unit),
                    go_quote(s)
                ));
            }
        };
        total += x * scale;
        rest = &rest[u..];
    }
    if total > 9.223_372_036_854_775e18 {
        return Err(invalid());
    }
    #[allow(clippy::cast_possible_truncation)]
    let t = total as i64;
    Ok(if neg { -t } else { t })
}

#[cfg(test)]
mod tests {
    #[test]
    fn duration() {
        assert_eq!(super::parse_duration("1.5s"), Ok(1_500_000_000));
        assert_eq!(super::parse_duration("1h2m"), Ok(3_720_000_000_000));
        assert!(super::parse_duration("1").is_err());
        assert!(super::parse_duration("1x").is_err());
        assert_eq!(super::canonical_key("content-type"), "Content-Type");
    }
}
