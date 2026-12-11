//! `tool/http.Serve` (Go's `pkg/tool/http/serve.go`): HTTP handlers declared as tasks.
//!
//! A `Serve` task is a service: it listens on its address (one server per address), adds its
//! route and completes. Once the command's tasks are done the servers accept requests until
//! the command is interrupted. Each request is served by a run loop forked from the
//! command's configuration with the request filled in at the task (Go's `ForkRunLoop`): it
//! runs the tasks the response needs, then writes the response the task describes.
//!
//! The configuration lives on the command's thread, so requests are served there, one at a
//! time, as the server threads hand them over.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use cuecue::flow::{self, Data, Job, Runner, TaskError};
use cuecue::{Context, Value};
use cuecue_registry::server::{Request, Response, Server};

use super::mux::{self, Mux, Route};
use super::{canonical_key, parse_headers};

/// A request handed to the command's thread: the server it came to, and where its response
/// goes.
enum Event {
    Request(usize, Request, Sender<Response>),
    Interrupt,
}

/// A server and its routes to `Serve` tasks.
struct Listener {
    addr: String,
    _server: Server,
    mux: Mux<Value>,
}

/// The servers the `Serve` tasks of a command started (Go's `muxers` and `listeners`).
pub(crate) struct Services {
    listeners: Vec<Listener>,
    events: Sender<Event>,
    queue: Option<Receiver<Event>>,
}

/// The services of a command, shared by its `Serve` tasks.
pub(crate) type Shared = Rc<RefCell<Services>>;

/// No servers yet.
pub(crate) fn services() -> Shared {
    let (events, queue) = mpsc::channel();
    Rc::new(RefCell::new(Services {
        listeners: Vec::new(),
        events,
        queue: Some(queue),
    }))
}

/// Go's `log.Printf`: the message on stderr after the date and time.
// The time is UTC: Go's `log` uses the local zone, which needs a zoneinfo reader.
fn log(msg: &str) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs();
    let (y, mo, da) = civil_from_days(i64::try_from(secs / 86400).unwrap_or(0));
    let rem = secs % 86400;
    eprintln!(
        "{y:04}/{mo:02}/{da:02} {:02}:{:02}:{:02} {msg}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    );
}

/// Howard Hinnant's `civil_from_days`: year, month and day of a day since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `http.Serve` (Go's `listenCmd`).
pub(crate) struct Serve(pub(crate) Shared);

impl Runner for Serve {
    fn is_service(&self) -> bool {
        true
    }

    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let addr = match ctx.lookup_field(task, "listenAddr") {
            Some(v) => ctx.value_string(v)?,
            None => return Err(TaskError::new("field not found: listenAddr")),
        };
        let mut s = self.0.borrow_mut();
        let i = if let Some(i) = s.listeners.iter().position(|l| l.addr == addr) {
            i
        } else {
            let tx = Mutex::new(s.events.clone());
            let index = s.listeners.len();
            let server = Server::listen(
                &addr,
                Arc::new(move |req: &Request| {
                    let (reply, resp) = mpsc::channel();
                    let sent = tx
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .send(Event::Request(index, req.clone(), reply));
                    match sent.ok().and_then(|()| resp.recv().ok()) {
                        Some(r) => r,
                        None => Response::text(503, "Service Unavailable"),
                    }
                }),
            )
            .map_err(|e| {
                TaskError::new(format!(
                    "cannot listen on {addr}: listen tcp {addr}: {}",
                    crate::os_err(&e)
                ))
            })?;
            log(&format!("listening on {}", server.addr()));
            s.listeners.push(Listener {
                addr: addr.clone(),
                _server: server,
                mux: Mux::default(),
            });
            s.listeners.len() - 1
        };
        let routing = ctx.lookup_field(task, "routing");
        let mut url = "/".to_owned();
        if let Some(p) = routing.and_then(|r| ctx.lookup_field(r, "path")) {
            url = ctx.value_string(p)?;
        }
        if let Some(m) = routing.and_then(|r| ctx.lookup_field(r, "method")) {
            url = format!("{} {url}", ctx.value_string(m)?);
        }
        log(&format!("adding handler for {url}"));
        let pattern = mux::parse(&url)
            .map_err(|e| TaskError::new(format!("parsing {}: {e}", crate::tool::go_quote(&url))))?;
        s.listeners[i].mux.add(pattern, task);
        Ok(Box::new(|| Ok(None)))
    }
}

/// Serves requests until the command is interrupted (Go's `StartBackground` and the wait
/// for `os.Interrupt` in `doTasks`). `root` is the command's configuration; `task_func`
/// finds the tasks of a forked run loop.
pub(crate) fn serve(
    ctx: &mut Context,
    services: &Shared,
    root: Value,
    task_func: &dyn Fn() -> Box<dyn flow::TaskFunc>,
) -> Result<(), TaskError> {
    let (queue, events) = {
        let mut s = services.borrow_mut();
        (s.queue.take(), s.events.clone())
    };
    let Some(queue) = queue else {
        return Ok(());
    };
    ctrlc::set_handler(move || {
        let _ = events.send(Event::Interrupt);
    })
    .map_err(|e| TaskError::new(e.to_string()))?;
    while let Ok(Event::Request(i, req, reply)) = queue.recv() {
        let resp = handle(ctx, services, root, i, &req, task_func);
        let _ = reply.send(resp);
    }
    Ok(())
}

/// Whether a `Serve` task started a server.
pub(crate) fn running(services: &Shared) -> bool {
    !services.borrow().listeners.is_empty()
}

/// The handler `listenCmd.Run` adds, behind the `ServeMux`.
fn handle(
    ctx: &mut Context,
    services: &Shared,
    root: Value,
    i: usize,
    req: &Request,
    task_func: &dyn Fn() -> Box<dyn flow::TaskFunc>,
) -> Response {
    let (escaped, query) = req.target.split_once('?').unwrap_or((&req.target, ""));
    let routed = {
        let s = services.borrow();
        match s.listeners[i].mux.route(&req.method, escaped, query) {
            Route::Found(task, vars) => Ok((*task, vars)),
            Route::Redirect(u) => Err(redirect(req, &u)),
            Route::MethodNotAllowed(ms) => {
                Err(Response::text(405, "Method Not Allowed").header("Allow", ms.join(", ")))
            }
            Route::NotFound => Err(Response::text(404, "404 page not found")),
        }
    };
    let (task, vars) = match routed {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let form = match parse_form(req, query) {
        Ok(f) => f,
        Err(e) => return Response::text(400, &format!("cannot parse form: {e}")),
    };
    let data = request_data(req, form, vars);
    let respond = Rc::new(RefCell::new(None));
    let result = flow::fill_task(ctx, root, task, "request", &data).and_then(|root| {
        let mut cfg = flow::Config::default();
        cfg.root = flow::field_path(ctx, task);
        cfg.infer_tasks = true;
        cfg.ignore_concrete = true;
        cfg.run_inferred_tasks = true;
        let f = Box::new(ForkTasks {
            path: ctx.path_string(task),
            respond: respond.clone(),
            inner: task_func(),
        });
        let mut c = flow::Controller::new(ctx, cfg, root, f);
        c.run(ctx).map_err(TaskError::from_error)
    });
    if let Err(e) = result {
        // Go's `errors.Details`, relative to the working directory.
        let mut e = ctx.task_error(&e);
        if let Ok(cwd) = crate::input::getwd() {
            e.sanitize(&cwd);
        }
        return Response::text(500, &format!("error handling request: {e}\n"));
    }
    respond.take().unwrap_or_else(Response::ok)
}

/// Go's `http.Redirect` with `StatusTemporaryRedirect`.
fn redirect(req: &Request, url: &str) -> Response {
    let mut r = Response::status(307).header("Location", url);
    if matches!(req.method.as_str(), "GET" | "HEAD") {
        r = r.header("Content-Type", "text/html; charset=utf-8");
    }
    if req.method == "GET" {
        let esc = url
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&#34;")
            .replace('\'', "&#39;");
        r.body = format!("<a href=\"{esc}\">Temporary Redirect</a>.\n\n").into_bytes();
    }
    r
}

/// Values by name, in the order first seen (Go's `url.Values`).
type Values = Vec<(String, Vec<String>)>;

fn add_value(vs: &mut Values, k: String, v: String) {
    match vs.iter_mut().find(|(n, _)| *n == k) {
        Some((_, x)) => x.push(v),
        None => vs.push((k, vec![v])),
    }
}

/// Go's `Request.ParseForm`: a form body of a `POST`, `PUT` or `PATCH`, then the query.
fn parse_form(req: &Request, query: &str) -> Result<Values, String> {
    let mut form = Values::new();
    let mut err = None;
    if matches!(req.method.as_str(), "POST" | "PUT" | "PATCH") {
        let ct = req
            .header("Content-Type")
            .unwrap_or("application/octet-stream");
        let media = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if media == "application/x-www-form-urlencoded" {
            let body = String::from_utf8_lossy(&req.body);
            err = parse_query(&body, &mut form).err();
        }
    }
    let q = parse_query(query, &mut form);
    match (err, q) {
        (Some(e), _) | (None, Err(e)) => Err(e),
        (None, Ok(())) => Ok(form),
    }
}

/// Go's `url.ParseQuery`: the first error, after parsing what it can.
fn parse_query(q: &str, out: &mut Values) -> Result<(), String> {
    let mut err = None;
    for kv in q.split('&') {
        if kv.is_empty() {
            continue;
        }
        if kv.contains(';') {
            err.get_or_insert_with(|| "invalid semicolon separator in query".to_owned());
            continue;
        }
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        match (query_unescape(k), query_unescape(v)) {
            (Ok(k), Ok(v)) => add_value(out, k, v),
            (Err(e), _) | (_, Err(e)) => {
                err.get_or_insert(e);
            }
        }
    }
    err.map_or(Ok(()), Err)
}

/// Go's `url.QueryUnescape`.
fn query_unescape(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let Some(x) = s
                    .get(i + 1..i + 3)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                else {
                    let bad = s.get(i..(i + 3).min(s.len())).unwrap_or(&s[i..]);
                    return Err(format!("invalid URL escape {}", crate::tool::go_quote(bad)));
                };
                out.push(x);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The `request` field Go fills in (`httpRequest`).
fn request_data(req: &Request, form: Values, vars: Vec<(String, String)>) -> Data {
    let strings = |vs: Vec<String>| Data::List(vs.into_iter().map(Data::String).collect());
    let mut header = Values::new();
    for (k, v) in &req.headers {
        let k = canonical_key(k);
        // Go's server keeps these out of `Header`.
        if !matches!(k.as_str(), "Host" | "Transfer-Encoding" | "Trailer") {
            add_value(&mut header, k, v.clone());
        }
    }
    let mut trailer = Values::new();
    for (k, v) in &req.trailers {
        add_value(&mut trailer, canonical_key(k), v.clone());
    }
    let map = |vs: Values| Data::Struct(vs.into_iter().map(|(k, v)| (k, strings(v))).collect());
    Data::Struct(vec![
        ("method".into(), Data::String(req.method.clone())),
        ("url".into(), Data::String(req.target.clone())),
        ("body".into(), Data::Bytes(req.body.clone())),
        ("form".into(), map(form)),
        ("header".into(), map(header)),
        ("trailer".into(), map(trailer)),
        (
            "pathValues".into(),
            Data::Struct(
                vars.into_iter()
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(k, v)| (k, Data::String(v)))
                    .collect(),
            ),
        ),
    ])
}

/// The tasks of a forked run loop: the served task writes the response (Go's `ForkRunLoop`
/// task function).
struct ForkTasks {
    path: String,
    respond: Rc<RefCell<Option<Response>>>,
    inner: Box<dyn flow::TaskFunc>,
}

impl flow::TaskFunc for ForkTasks {
    fn task(&mut self, ctx: &mut Context, v: Value) -> Result<Option<Box<dyn Runner>>, TaskError> {
        if ctx.path_string(v) == self.path {
            return Ok(Some(Box::new(Respond(self.respond.clone()))));
        }
        self.inner.task(ctx, v)
    }
}

/// Go's `serveCmd`: builds the whole response before any of it is written, so that a failure
/// leaves only the error response.
struct Respond(Rc<RefCell<Option<Response>>>);

/// Go's `httpguts.ValidTrailerHeader`.
fn valid_trailer(k: &str) -> bool {
    !matches!(
        k,
        "Authorization"
            | "Cache-Control"
            | "Connection"
            | "Content-Encoding"
            | "Content-Length"
            | "Content-Range"
            | "Content-Type"
            | "Expect"
            | "Host"
            | "Keep-Alive"
            | "Max-Forwards"
            | "Pragma"
            | "Proxy-Authenticate"
            | "Proxy-Authorization"
            | "Proxy-Connection"
            | "Range"
            | "Realm"
            | "Te"
            | "Trailer"
            | "Transfer-Encoding"
            | "Www-Authenticate"
    )
}

impl Runner for Respond {
    fn is_service(&self) -> bool {
        true
    }

    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let Some(response) = ctx.lookup_field(task, "response") else {
            *self.0.borrow_mut() = Some(Response::ok());
            return Ok(Box::new(|| Ok(None)));
        };
        let pos = ctx.pos(response);
        let canon = |h: Vec<(String, String)>| {
            h.into_iter()
                .map(|(k, v)| (canonical_key(&k), v))
                .collect::<Vec<_>>()
        };
        let headers = canon(
            parse_headers(ctx, response, "header")
                .map_err(|e| e.wrapf(pos, "cannot parse headers"))?,
        );
        let mut trailers = canon(
            parse_headers(ctx, response, "trailer")
                .map_err(|e| e.wrapf(pos, "cannot parse trailers"))?,
        );
        trailers.sort_by(|a, b| a.0.cmp(&b.0));
        let mut keys: Vec<String> = trailers.iter().map(|(k, _)| k.clone()).collect();
        keys.dedup();
        for k in &keys {
            if !valid_trailer(k) {
                return Err(TaskError::at(
                    pos,
                    format!("{k} is not allowed as a trailer"),
                ));
            }
        }
        let get = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        if !trailers.is_empty() {
            if get("Content-Length").is_some_and(|v| !v.is_empty()) {
                return Err(TaskError::at(
                    pos,
                    "trailers cannot be sent with a Content-Length header",
                ));
            }
            if get("Transfer-Encoding") == Some("identity") {
                return Err(TaskError::at(
                    pos,
                    "trailers cannot be sent with an identity Transfer-Encoding",
                ));
            }
        }
        let mut status = 200;
        if let Some(sc) = ctx.lookup_field(response, "statusCode") {
            let p = ctx.pos(sc);
            let n = ctx
                .value_int64(sc)
                .map_err(|e| e.wrapf(p, "invalid response status code"))?;
            status = u16::try_from(n)
                .ok()
                .filter(|s| (100..=999).contains(s))
                .ok_or_else(|| {
                    TaskError::at(
                        p,
                        format!("response status code {n} is not in the range [100, 999]"),
                    )
                })?;
        }
        let mut body = Vec::new();
        if let Some(b) = ctx.lookup_field(response, "body") {
            let p = ctx.pos(b);
            body = ctx
                .value_bytes(b)
                .map_err(|e| e.wrapf(p, "cannot encode response"))?;
        }
        let mut r = Response::status(status);
        r.headers = headers;
        for k in keys {
            r.headers.push(("Trailer".into(), k));
        }
        // A 1xx, 204 or 304 response has no body (Go's `bodyAllowedForStatus`).
        if !matches!(status, 100..=199 | 204 | 304) {
            r.body = body;
        }
        r.trailers = trailers;
        *self.0.borrow_mut() = Some(r);
        Ok(Box::new(|| Ok(None)))
    }
}
