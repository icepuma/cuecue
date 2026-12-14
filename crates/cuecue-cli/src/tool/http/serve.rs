//! `tool/http.Serve` (Go's `pkg/tool/http/serve.go`): HTTP handlers declared as tasks.
//!
//! A `Serve` task is a service: it listens on its address (one server per address), adds its
//! route and completes. A server accepts requests once no service task is ready to run or
//! running (Go's `StartBackgroundWhenReady`), so that all the routes that can be added are
//! in place; it serves them until the command is interrupted. Each request is served by a
//! run loop forked from the configuration with the request filled in at the task (Go's
//! `ForkRunLoop`): it runs the tasks the response needs, then writes the response the task
//! describes.
//!
//! The configuration lives on the command's thread, so the server threads hand the requests
//! to it: the run loop waiting there, which a [`flow::Waker`] wakes, serves them while its
//! tasks run, as do the forked run loops; once the command's tasks are done, [`serve`]
//! does.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use cuecue::flow::{self, Controller, Data, Job, Runner, TaskError};
use cuecue::{Context, Value};
use cuecue_registry::server::{Request, Response, Server};

use super::mux::{self, Mux, Route};
use super::{canonical_key, parse_headers};

/// Where Go's `listenCmd.Run` adds a route, as a conflict between routes reports it (the
/// `cue` binary is built with `-trimpath`).
const HANDLE_LOC: &str = "cuelang.org/go/pkg/tool/http/serve.go:137";

/// What the command's thread is handed.
#[derive(Clone)]
enum Event {
    /// A request to a server, and where its response goes.
    Request(usize, Request, Sender<Response>),
    /// SIGINT.
    Interrupt,
}

/// A server and its routes to `Serve` tasks.
struct Listener {
    addr: String,
    server: Server,
    mux: Mux<Value>,
}

/// The servers the `Serve` tasks of a command started (Go's `muxers` and `listeners`).
pub(crate) struct Services {
    listeners: Vec<Listener>,
    events: Sender<Event>,
    queue: Receiver<Event>,
    waker: flow::Waker,
    interrupted: bool,
    /// The tasks of a forked run loop, other than the served one.
    fork_tasks: ForkTasksFn,
}

/// Makes the task function of a forked run loop.
pub(crate) type ForkTasksFn = Box<dyn Fn(&Shared) -> Box<dyn flow::TaskFunc>>;

/// The services of a command, shared by its `Serve` tasks.
pub(crate) type Shared = Rc<RefCell<Services>>;

/// No servers yet; `fork_tasks` finds the tasks of the run loops that serve requests.
pub(crate) fn services(fork_tasks: ForkTasksFn) -> Shared {
    let (events, queue) = mpsc::channel();
    Rc::new(RefCell::new(Services {
        listeners: Vec::new(),
        events,
        queue,
        waker: flow::Waker::default(),
        interrupted: false,
        fork_tasks,
    }))
}

/// The host of the run loops of a command with services ([`flow::Config::events`]).
pub(crate) fn events(services: &Shared) -> flow::Events {
    let waker = services.borrow().waker.clone();
    flow::Events::new(Rc::new(Host(services.clone())), waker)
}

/// Go's `StartBackgroundWhenReady`, and the requests to serve meanwhile.
struct Host(Shared);

impl flow::Host for Host {
    fn update(&self, ctx: &mut Context, c: &Controller) {
        if !c.services_busy() {
            start_background(&self.0);
        }
        loop {
            let ev = self.0.borrow().queue.try_recv();
            let Ok(ev) = ev else { break };
            dispatch(ctx, &self.0, ev);
        }
    }
}

/// Go's `StartBackground`: the servers accept requests.
fn start_background(services: &Shared) {
    for l in &mut services.borrow_mut().listeners {
        l.server.start();
    }
}

fn dispatch(ctx: &mut Context, services: &Shared, ev: Event) {
    match ev {
        Event::Request(i, req, reply) => {
            let resp = handle(ctx, services, i, &req);
            let _ = reply.send(resp);
        }
        Event::Interrupt => services.borrow_mut().interrupted = true,
    }
}

/// Go's `log.Printf`: the message on stderr, with no date or time, as `cue` clears the
/// standard logger's flags (in `internal/core/adt`).
fn log(msg: &str) {
    eprintln!("{msg}");
}

/// Go's `panic` with an error: the process ends at once, with status 2.
fn panic_exit(msg: &str) -> ! {
    eprint!("panic: {}\n\n", msg.replace('\n', "\n\t"));
    std::process::exit(2)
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
            let waker = s.waker.clone();
            let index = s.listeners.len();
            let server = Server::bind(
                &addr,
                Arc::new(move |req: &Request| {
                    let (reply, resp) = mpsc::channel();
                    let sent = tx
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .send(Event::Request(index, req.clone(), reply));
                    waker.wake();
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
                server,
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
        // Go's `ServeMux.HandleFunc` panics on a pattern it cannot add.
        let added = mux::parse(&url)
            .map_err(|e| format!("parsing {}: {e}", crate::tool::go_quote(&url)))
            .and_then(|p| s.listeners[i].mux.add(p, task, HANDLE_LOC));
        if let Err(e) = added {
            panic_exit(&e);
        }
        Ok(Box::new(|| Ok(None)))
    }
}

/// Serves requests until the command is interrupted, if a `Serve` task started a server
/// (Go's `StartBackground` and the wait for `os.Interrupt` in `doTasks`).
pub(crate) fn serve(ctx: &mut Context, services: &Shared) -> Result<(), TaskError> {
    start_background(services);
    if services.borrow().listeners.is_empty() {
        return Ok(());
    }
    let events = services.borrow().events.clone();
    crate::signal::notify(&[crate::signal::SIGINT], events, Event::Interrupt)
        .map_err(|e| TaskError::new(e.to_string()))?;
    while !services.borrow().interrupted {
        let ev = services.borrow().queue.recv();
        match ev {
            Ok(Event::Request(i, req, reply)) => {
                dispatch(ctx, services, Event::Request(i, req, reply));
            }
            Ok(Event::Interrupt) | Err(_) => break,
        }
    }
    Ok(())
}

/// The handler `listenCmd.Run` adds, behind the `ServeMux`.
fn handle(ctx: &mut Context, services: &Shared, i: usize, req: &Request) -> Response {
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
    let result = flow::fill_task(ctx, task, "request", &data).and_then(|root| {
        let mut cfg = flow::Config::default();
        cfg.root = flow::field_path(ctx, task);
        cfg.infer_tasks = true;
        cfg.ignore_concrete = true;
        cfg.run_inferred_tasks = true;
        cfg.events = Some(events(services));
        let inner = (services.borrow().fork_tasks)(services);
        let f = Box::new(ForkTasks {
            path: ctx.path_string(task),
            respond: respond.clone(),
            inner,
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
