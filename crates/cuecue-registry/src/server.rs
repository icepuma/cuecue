//! An in-process OCI registry: a minimal HTTP/1.1 server and an in-memory store answering the
//! OCI distribution endpoints, ported from `ociregistry`'s `ociserver` over `ocimem`. It backs
//! `cue mod registry` and the test registries.

use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod memory;
mod sniff;

pub use memory::{AccessCheck, Memory, OciError, Repo, TagHook};

/// Header (or trailer) names and values, in order.
pub type Headers = Vec<(String, String)>;

/// An HTTP request as the handler sees it: path and query percent-decoded.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    /// The request target as sent (`/path?query`).
    pub target: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The trailers after a chunked body.
    pub trailers: Vec<(String, String)>,
}

impl Request {
    /// The first header named `name`, case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// An HTTP response, written as Go's `net/http` server writes what a handler wrote in one
/// go: `Date`, `Content-Length` and a sniffed `Content-Type` are added unless a header sets
/// them; with trailers, or a body over 2048 bytes and no `Content-Length`, the body is
/// sent chunked, followed by the trailers.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub trailers: Vec<(String, String)>,
}

impl Response {
    /// An empty `200 OK`.
    pub fn ok() -> Self {
        Response::status(200)
    }

    /// An empty response with `status`.
    pub fn status(status: u16) -> Self {
        Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
            trailers: Vec::new(),
        }
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.to_owned(), v.into()));
        self
    }

    /// `ociserver`'s error response: the status for the error's code and its JSON body.
    pub fn error(e: &OciError) -> Self {
        Response {
            status: e.status(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: e.body(),
            trailers: Vec::new(),
        }
    }

    /// Go's `http.Error`.
    pub fn text(status: u16, msg: &str) -> Self {
        Response {
            status,
            headers: vec![
                ("Content-Type".into(), "text/plain; charset=utf-8".into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
            ],
            body: format!("{msg}\n").into_bytes(),
            trailers: Vec::new(),
        }
    }
}

/// A request handler, called concurrently from the connection threads.
pub type Handler = Arc<dyn Fn(&Request) -> Response + Send + Sync>;

/// A listening HTTP server; dropping it stops accepting connections.
pub struct Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    /// Requests being handled.
    busy: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
    /// The listener and handler of a server not started yet.
    idle: Option<(TcpListener, Handler)>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Listens on `addr` (as Go's `net.Listen("tcp", addr)`, which prefers an IPv4 address
    /// for a host name) and serves each connection on its own thread.
    pub fn listen(addr: &str, handler: Handler) -> io::Result<Self> {
        let mut s = Server::bind(addr, handler)?;
        s.start();
        Ok(s)
    }

    /// Listens on `addr` like [`Server::listen`], but leaves the connections waiting until
    /// [`Server::start`].
    pub fn bind(addr: &str, handler: Handler) -> io::Result<Self> {
        let mut addrs: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
        addrs.sort_by_key(SocketAddr::is_ipv6);
        let l = TcpListener::bind(&addrs[..])?;
        Ok(Server {
            addr: l.local_addr()?,
            stop: Arc::new(AtomicBool::new(false)),
            busy: Arc::new(AtomicUsize::new(0)),
            thread: None,
            idle: Some((l, handler)),
        })
    }

    /// Starts accepting connections, if it has not yet.
    pub fn start(&mut self) {
        let Some((l, handler)) = self.idle.take() else {
            return;
        };
        let stopped = self.stop.clone();
        let in_flight = self.busy.clone();
        self.thread = Some(std::thread::spawn(move || {
            for conn in l.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let h = handler.clone();
                let busy = in_flight.clone();
                std::thread::spawn(move || {
                    let _ = handle_conn(conn, &*h, &busy);
                });
            }
        }));
    }

    /// The address it listens on, as `host:port`.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Go's `http.Server.Shutdown`: stops accepting connections, then waits up to `timeout`
    /// for the requests in progress to finish; `false` if they did not.
    pub fn shutdown(self, timeout: Duration) -> bool {
        let busy = self.busy.clone();
        drop(self);
        let deadline = Instant::now() + timeout;
        while busy.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            // Wake the accept loop so it sees the stop flag.
            let _ = TcpStream::connect(self.addr);
            let _ = t.join();
        }
    }
}

/// Serves HTTP/1.1 requests on one connection until the client closes it.
fn handle_conn(
    conn: TcpStream,
    handler: &dyn Fn(&Request) -> Response,
    busy: &AtomicUsize,
) -> io::Result<()> {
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
        let (body, trailers) = if chunked {
            read_chunked(&mut reader)?
        } else {
            let mut body = vec![0; len];
            reader.read_exact(&mut body)?;
            (body, Vec::new())
        };
        let (path, raw_query) = target.split_once('?').unwrap_or((&target, ""));
        let req = Request {
            method,
            target: target.clone(),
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
            trailers,
        };
        busy.fetch_add(1, Ordering::SeqCst);
        let res = respond(&mut writer, &req, &handler(&req));
        busy.fetch_sub(1, Ordering::SeqCst);
        if !res? {
            return Ok(());
        }
    }
}

/// Go buffers this much of a body before it starts sending it chunked
/// (`bufferBeforeChunkingSize`).
const BUFFER_BEFORE_CHUNKING: usize = 2048;

/// Writes `resp` to the request's connection as Go's `chunkWriter.writeHeader` and
/// `extraHeader.Write` do; `false` if the connection must be closed after it.
fn respond(writer: &mut impl Write, req: &Request, resp: &Response) -> io::Result<bool> {
    let has = |name: &str| {
        resp.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(name))
    };
    let get = |name: &str| {
        resp.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map_or("", |(_, v)| v.as_str())
    };
    let head = req.method == "HEAD";
    // Go's `bodyAllowedForStatus`.
    let body_allowed = !matches!(resp.status, 100..=199 | 204 | 304);
    let has_cl = !get("Content-Length").is_empty();
    let te = get("Transfer-Encoding");
    let trailers = !resp.trailers.is_empty();
    // The handler is done when the body fits Go's buffer; a larger one is written before.
    let done = resp.body.len() <= BUFFER_BEFORE_CHUNKING;
    let mut content_length = None;
    if done
        && !trailers
        && te.is_empty()
        && body_allowed
        && !has_cl
        && (!head || !resp.body.is_empty())
    {
        content_length = Some(resp.body.len());
    }
    let mut content_type = None;
    if body_allowed
        && !has("Content-Type")
        && get("Content-Encoding").is_empty()
        && te.is_empty()
        && !resp.body.is_empty()
    {
        content_type = Some(sniff::detect_content_type(&resp.body));
    }
    let chunked = !head && body_allowed && content_length.is_none() && !has_cl && te.is_empty();
    let keep_open = te.is_empty() || te.eq_ignore_ascii_case("chunked");

    let mut headers: Vec<&(String, String)> = resp
        .headers
        .iter()
        .filter(|(k, _)| {
            body_allowed
                || !["Content-Type", "Content-Length", "Transfer-Encoding"]
                    .iter()
                    .any(|h| k.eq_ignore_ascii_case(h))
        })
        .filter(|(k, _)| !(chunked && k.eq_ignore_ascii_case("Transfer-Encoding")))
        .collect();
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = format!(
        "HTTP/1.1 {} {}\r\n",
        resp.status,
        crate::status_text(resp.status)
    );
    for (k, v) in headers {
        let _ = write!(out, "{k}: {v}\r\n");
    }
    if !has("Date") {
        let _ = write!(out, "Date: {}\r\n", http_date(SystemTime::now()));
    }
    if let Some(n) = content_length {
        let _ = write!(out, "Content-Length: {n}\r\n");
    }
    if let Some(ct) = content_type {
        let _ = write!(out, "Content-Type: {ct}\r\n");
    }
    if !keep_open {
        out.push_str("Connection: close\r\n");
    }
    if chunked {
        out.push_str("Transfer-Encoding: chunked\r\n");
    }
    out.push_str("\r\n");
    if head || !body_allowed {
        writer.write_all(out.as_bytes())?;
        writer.flush()?;
        return Ok(keep_open);
    }
    if !chunked {
        writer.write_all(out.as_bytes())?;
        writer.write_all(&resp.body)?;
        writer.flush()?;
        return Ok(keep_open);
    }
    if !resp.body.is_empty() {
        let _ = write!(out, "{:x}\r\n", resp.body.len());
        writer.write_all(out.as_bytes())?;
        writer.write_all(&resp.body)?;
        out = String::from("\r\n");
    }
    out.push_str("0\r\n");
    for (k, v) in &resp.trailers {
        let _ = write!(out, "{k}: {v}\r\n");
    }
    out.push_str("\r\n");
    writer.write_all(out.as_bytes())?;
    writer.flush()?;
    Ok(true)
}

/// `t` in Go's `http.TimeFormat` (`Mon, 02 Jan 2006 15:04:05 GMT`).
fn http_date(t: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = secs / 86400;
    let rem = secs % 86400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{}, {d:02} {} {y:04} {:02}:{:02}:{:02} GMT",
        DAYS[usize::try_from(days % 7).unwrap_or(0)],
        MONTHS[usize::try_from(m - 1).unwrap_or(0)],
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days`: year, month and day of a day since 1970-01-01.
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + u64::from(month <= 2), month, day)
}

/// A `Transfer-Encoding: chunked` request body (the client sends a body-less POST that way)
/// and its trailers.
fn read_chunked(reader: &mut impl BufRead) -> io::Result<(Vec<u8>, Headers)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad chunk");
    let mut body = Vec::new();
    loop {
        let mut size = String::new();
        reader.read_line(&mut size)?;
        let size = size.trim_end();
        let hex = size.split_once(';').map_or(size, |(h, _)| h);
        let n = usize::from_str_radix(hex, 16).map_err(|_| bad())?;
        if n == 0 {
            // Trailers, then the blank line.
            let mut trailers = Vec::new();
            loop {
                let mut l = String::new();
                if reader.read_line(&mut l)? == 0 || l.trim_end().is_empty() {
                    return Ok((body, trailers));
                }
                if let Some((k, v)) = l.trim_end().split_once(':') {
                    trailers.push((k.trim().to_owned(), v.trim().to_owned()));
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

/// Decodes `%XX` escapes and `+` (as a space), as for a query string.
pub fn percent_decode(s: &str) -> String {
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
