//! The testscript `curl` command of Go's `cmd/cue` script tests: a small HTTP/1.1 client with
//! `-X`, `-H`, `-d`, `-L`, `-w`, `-f`, and `--trailer` (sent with a chunked body).

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

/// Runs `curl args`; returns stdout, or the error that fails the script. `neg` is `! curl`.
pub(crate) fn curl(neg: bool, args: &[String]) -> Result<Vec<u8>, String> {
    let mut method = "GET".to_owned();
    let (mut headers, mut trailers) = (Vec::new(), Vec::new());
    let mut data = String::new();
    let (mut follow, mut fail_on_error) = (false, false);
    let mut write_format = String::new();
    let mut url = String::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = args.get(i + 1).cloned();
        let takes_value = matches!(a, "-X" | "-H" | "--trailer" | "-d" | "-w") && next.is_some();
        match (a, next) {
            ("-X", Some(v)) => method = v,
            ("-H", Some(v)) => headers.push(v),
            ("--trailer", Some(v)) => trailers.push(v),
            ("-d", Some(v)) => {
                data = v;
                if method == "GET" {
                    "POST".clone_into(&mut method);
                }
            }
            ("-L", _) => follow = true,
            ("-f", _) => fail_on_error = true,
            ("-w", Some(v)) => write_format = v,
            (a, _) if !a.starts_with('-') => a.clone_into(&mut url),
            (a, _) => return Err(format!("curl: unsupported argument {a:?}")),
        }
        i += if takes_value { 2 } else { 1 };
    }
    if url.is_empty() {
        return Err("curl: no URL specified".into());
    }
    let split = |h: &String| {
        let (k, v) = h.split_once(':').unwrap_or((h, ""));
        (k.trim().to_owned(), v.trim().to_owned())
    };
    let headers: Vec<_> = headers.iter().map(split).collect();
    let trailers: Vec<_> = trailers.iter().map(split).collect();
    let mut body = data.into_bytes();
    let resp = loop {
        let resp = request(&method, &url, &headers, &body, &trailers)?;
        // Go's `http.Client` redirect policy.
        let location = resp.header("Location");
        match (follow, resp.status, location) {
            (true, 301..=303, Some(loc)) => {
                if method != "HEAD" {
                    "GET".clone_into(&mut method);
                }
                body.clear();
                url = resolve(&url, &loc);
            }
            (true, 307 | 308, Some(loc)) => url = resolve(&url, &loc),
            _ => break resp,
        }
    };
    let mut out = resp.body;
    if !write_format.is_empty() {
        let w = write_format
            .replace("\\n", "\n")
            .replace("%{http_code}", &resp.status.to_string());
        out.extend_from_slice(w.as_bytes());
    }
    let failed = fail_on_error && resp.status >= 400;
    if failed && !neg {
        return Err(format!("curl: HTTP {}", resp.status));
    }
    if !failed && neg {
        return Err(format!(
            "curl: expected failure but got HTTP {}",
            resp.status
        ));
    }
    Ok(out)
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }
}

/// `Location` relative to `base`: absolute URLs as they are, paths on `base`'s host.
fn resolve(base: &str, loc: &str) -> String {
    if loc.contains("://") {
        return loc.to_owned();
    }
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or(rest);
    format!("http://{host}{loc}")
}

/// One request as Go's transport sends it: `Content-Length` for a body, or a chunked body
/// followed by the trailers.
fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    trailers: &[(String, String)],
) -> Result<Response, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("curl: unsupported URL {url:?}"))?;
    let (host, path) = rest.find('/').map_or((rest, "/"), |i| rest.split_at(i));
    let mut conn = TcpStream::connect(host).map_err(|e| format!("{method} {url:?}: {e}"))?;
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Go-http-client/1.1\r\n");
    if trailers.is_empty() {
        if !body.is_empty() {
            let _ = write!(req, "Content-Length: {}\r\n", body.len());
        }
    } else {
        req.push_str("Transfer-Encoding: chunked\r\n");
        let mut names: Vec<&str> = trailers.iter().map(|(k, _)| k.as_str()).collect();
        names.dedup();
        let _ = write!(req, "Trailer: {}\r\n", names.join(","));
    }
    for (k, v) in headers {
        let _ = write!(req, "{k}: {v}\r\n");
    }
    req.push_str("Connection: close\r\n\r\n");
    let mut wire = req.into_bytes();
    if trailers.is_empty() {
        wire.extend_from_slice(body);
    } else {
        if !body.is_empty() {
            wire.extend_from_slice(format!("{:x}\r\n", body.len()).as_bytes());
            wire.extend_from_slice(body);
            wire.extend_from_slice(b"\r\n");
        }
        wire.extend_from_slice(b"0\r\n");
        for (k, v) in trailers {
            wire.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
        }
        wire.extend_from_slice(b"\r\n");
    }
    conn.write_all(&wire).map_err(|e| e.to_string())?;
    read_response(&mut BufReader::new(conn), method).map_err(|e| format!("{method} {url:?}: {e}"))
}

fn read_response(r: &mut impl BufRead, method: &str) -> std::io::Result<Response> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_owned());
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| bad("malformed HTTP response"))?;
    let mut headers = Vec::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l)? == 0 || l.trim_end().is_empty() {
            break;
        }
        if let Some((k, v)) = l.trim_end().split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let resp = Response {
        status,
        headers,
        body: Vec::new(),
    };
    let mut body = Vec::new();
    if method == "HEAD" || matches!(status, 100..=199 | 204 | 304) {
        // No body.
    } else if resp
        .header("Transfer-Encoding")
        .is_some_and(|t| t.eq_ignore_ascii_case("chunked"))
    {
        loop {
            let mut size = String::new();
            r.read_line(&mut size)?;
            let size = size.trim_end();
            let hex = size.split_once(';').map_or(size, |(h, _)| h);
            let n = usize::from_str_radix(hex, 16).map_err(|_| bad("bad chunk"))?;
            if n == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + n, 0);
            r.read_exact(&mut body[start..])?;
            let mut crlf = [0; 2];
            r.read_exact(&mut crlf)?;
        }
    } else if let Some(n) = resp.header("Content-Length").and_then(|n| n.parse().ok()) {
        body.resize(n, 0);
        r.read_exact(&mut body)?;
    } else {
        r.read_to_end(&mut body)?;
    }
    Ok(Response { body, ..resp })
}
