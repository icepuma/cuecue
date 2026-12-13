//! JSON-RPC framing and per-editor document overlays.
use super::{
    connection,
    profile::Profile,
    validator::{self, Validators},
};
use super::{package::path, workspace::Workspace};
use cuecue_format::{Node, NodeId};
use cuecue_tools::{SourceFile, astutil};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::mpsc;
use std::time::Instant;
use std::{borrow::Cow, path::PathBuf};

fn read(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 && length.is_none() {
            return Ok(None);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let (key, value) = line.split_once(':').ok_or(io::ErrorKind::InvalidData)?;
        if key.eq_ignore_ascii_case("Content-Length") {
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| io::ErrorKind::InvalidData)?,
            );
        }
    }
    let size = length.ok_or(io::ErrorKind::InvalidData)?;
    let mut body = Vec::new();
    input.take(size as u64).read_to_end(&mut body)?;
    if body.len() != size {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(body))
}

fn send(out: &mut impl Write, msg: &Value) -> io::Result<()> {
    frame(out, msg.to_string().as_bytes())
}

pub(super) fn forward(reader: impl Read, mut writer: impl Write) -> io::Result<()> {
    let mut input = BufReader::new(reader);
    while let Some(body) = read(&mut input)? {
        frame(&mut writer, &body)?;
        if serde_json::from_slice::<Value>(&body).is_ok_and(|msg| msg["method"] == "exit") {
            break;
        }
    }
    Ok(())
}

fn frame(out: &mut impl Write, body: &[u8]) -> io::Result<()> {
    write!(out, "Content-Length: {}\r\n\r\n", body.len())?;
    out.write_all(body)?;
    out.flush()
}

#[derive(Default, PartialEq)]
enum State {
    #[default]
    New,
    Starting,
    Ready,
    Shutdown,
}

#[derive(Default)]
pub(super) struct Document {
    pub text: String,
    pub version: i64,
    diagnostics: Vec<Value>,
    pub external: Vec<Value>,
    pending: bool,
}

#[derive(Default)]
pub(super) struct Session {
    state: State,
    pub cache: std::sync::Arc<cuecue::ParseCache>,
    pub docs: BTreeMap<String, Document>,
    pub document_changes: bool,
    pub delay_actions: bool,
    pub workspace: Workspace,
    pub validators: Option<Validators>,
    deadline: Option<Instant>,
}

type Error = (i32, Cow<'static, str>);
pub(super) type Reply = Result<Value, Error>;
const INVALID: Error = (-32602, Cow::Borrowed("Invalid params"));
const UNKNOWN: Error = (-32601, Cow::Borrowed("Method not found"));

// Keep at most one incoming frame queued. The session can publish
// diagnostics after a quiet period even when the editor stops sending.
pub(super) enum Frame {
    Editor(io::Result<serde_json::Result<Value>>),
    Validator(PathBuf, connection::Event),
    End,
}
fn incoming(reader: impl Read + Send + 'static, tx: mpsc::SyncSender<Frame>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("lsp-input".into())
        .spawn(move || {
            let mut input = BufReader::new(reader);
            loop {
                let frame = match read(&mut input) {
                    Ok(Some(body)) => serde_json::from_slice::<Value>(&body),
                    Ok(None) => {
                        let _ = tx.send(Frame::End);
                        break;
                    }
                    Err(err) => {
                        let _ = tx.send(Frame::Editor(Err(err)));
                        break;
                    }
                };
                let exit = frame.as_ref().is_ok_and(|msg| msg["method"] == "exit");
                if tx.send(Frame::Editor(Ok(frame))).is_err() || exit {
                    break;
                }
            }
        })?;
    Ok(())
}

// Wait for the editor to create the progress token. Preserve concurrent
// messages in arrival order. Reporting is optional if the client stalls.
fn acknowledge(id: u64, input: &mpsc::Receiver<Frame>, queued: &mut VecDeque<Frame>) -> bool {
    let until = Instant::now() + std::time::Duration::from_secs(2);
    while queued.len() < 16 && Instant::now() < until {
        let Ok(frame) = input.recv_timeout(until.saturating_duration_since(Instant::now())) else {
            break;
        };
        if let Frame::Editor(Ok(Ok(reply))) = &frame
            && reply.get("method").is_none()
            && reply["id"] == id
        {
            return reply.get("result").is_some();
        }
        queued.push_back(frame);
    }
    false
}

pub(super) fn run(
    reader: impl Read + Send + 'static,
    mut out: impl Write,
    profile: Option<Profile>,
) -> io::Result<()> {
    let (tx, input) = mpsc::sync_channel(1);
    incoming(reader, tx.clone())?;
    let validators = profile.map(|profile| Validators {
        profile,
        tx,
        repos: BTreeMap::new(),
    });
    let mut queued = VecDeque::new();
    let mut session = Session {
        validators,
        cache: std::sync::Arc::new(cuecue::ParseCache::new(128)),
        ..Session::default()
    };
    loop {
        let frame = if let Some(frame) = queued.pop_front() {
            frame
        } else if let Some(deadline) = session.deadline {
            match input.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(frame) => frame,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    session.deadline = None;
                    for (uri, doc) in &mut session.docs {
                        if std::mem::take(&mut doc.pending) {
                            send(&mut out, &doc.publish(uri))?;
                        }
                    }
                    continue;
                }
            }
        } else if let Ok(frame) = input.recv() {
            frame
        } else {
            break;
        };
        let frame = match frame {
            Frame::End => break,
            Frame::Validator(dir, event) => {
                if session.state == State::Ready {
                    session.validator_event(&dir, event);
                }
                for notification in session.workspace.outbox.drain(..) {
                    send(&mut out, &notification)?;
                }
                continue;
            }
            Frame::Editor(frame) => frame?,
        };
        let Ok(msg) = frame else {
            send(
                &mut out,
                &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            )?;
            continue;
        };
        if let Some(method) = msg["method"].as_str() {
            if method == "exit" {
                break;
            }
            if method == "initialized" && session.state == State::Starting {
                session.workspace.register_configuration();
            }
            let progress = session.workspace.progress(method);
            for notification in session.workspace.outbox.drain(..) {
                send(&mut out, &notification)?;
            }
            let progress =
                progress.filter(|p| p.id.is_none_or(|id| acknowledge(id, &input, &mut queued)));
            if let Some(p) = &progress {
                send(&mut out, &p.begin)?;
            }
            let reply = session.handle(method, &msg["params"]);
            session.workspace.finish(progress, method);
            if let Some(id) = msg.get("id") {
                let response = match reply {
                    Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                    Err((code, message)) => {
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
                    }
                };
                send(&mut out, &response)?;
            }
        } else if msg.get("result").is_some() || msg.get("error").is_some() {
            session.workspace.response(&msg);
            session.workspace.finish(None, "");
        } else {
            send(
                &mut out,
                &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}}),
            )?;
        }
        for notification in session.workspace.outbox.drain(..) {
            send(&mut out, &notification)?;
        }
    }
    Ok(())
}

impl Session {
    fn handle(&mut self, method: &str, p: &Value) -> Reply {
        match (&self.state, method) {
            (State::New, "initialize") => {
                self.workspace.initialize(p).map_err(|e| (0, e.into()))?;
                self.state = State::Starting;
                self.document_changes = p
                    .pointer("/capabilities/workspace/workspaceEdit/documentChanges")
                    == Some(&Value::Bool(true));
                let actions =
                    self.action_capability(&p["capabilities"]["textDocument"]["codeAction"]);
                let rename = if p.pointer("/capabilities/textDocument/rename/prepareSupport")
                    == Some(&Value::Bool(true))
                {
                    json!({"prepareProvider":true})
                } else {
                    json!(true)
                };
                return Ok(json!({"serverInfo":{"name":"cuelsp","version":"v0.18.0"},
                    "capabilities":{"workspace":{"workspaceFolders":{"supported":true,"changeNotifications":"workspace/didChangeWorkspaceFolders"}},
                    "textDocumentSync":{"change":2,"openClose":true,"save":{}},
                    "codeLensProvider":{},"executeCommandProvider":{"commands":[validator::COMMAND]},
                    "codeActionProvider":actions,"documentFormattingProvider":true,"documentSymbolProvider":true,
                    "definitionProvider":true,"referencesProvider":true,"renameProvider":rename,
                    "hoverProvider":true,"completionProvider":{"triggerCharacters":["."]}}}));
            }
            (State::Starting, "initialized") => {
                self.state = State::Ready;
                self.workspace.initialized();
                return Ok(Value::Null);
            }
            (State::Ready | State::Starting, "shutdown") => {
                self.state = State::Shutdown;
                self.deadline = None;
                return Ok(Value::Null);
            }
            (State::Shutdown, _) | (_, "initialize") => {
                return Err((-32600, "Invalid Request".into()));
            }
            (State::Ready, _) => (),
            _ => return Err((-32002, "Server not initialized".into())),
        }
        if method == "workspace/didChangeWorkspaceFolders" {
            self.workspace.change(&p["event"]);
            return Ok(Value::Null);
        }
        if method == "workspace/didChangeConfiguration" {
            self.workspace.configure();
            return Ok(Value::Null);
        }
        if method == "workspace/executeCommand" {
            return self.execute(p);
        }
        if method == "workspace/didChangeWatchedFiles" {
            for change in p["changes"].as_array().into_iter().flatten() {
                if let Some(uri) = change["uri"].as_str() {
                    self.invalidate(uri, false);
                }
            }
            self.workspace.disk_changes(&p["changes"]);
            self.refresh(None);
            return Ok(Value::Null);
        }
        if method == "codeAction/resolve" {
            return Ok(self.resolve_action(p).unwrap_or(Value::Null));
        }
        if !method.starts_with("textDocument/") {
            return Err(UNKNOWN);
        }
        let doc = &p["textDocument"];
        let uri = doc["uri"].as_str().ok_or(INVALID)?;
        let version = doc["version"].as_i64().unwrap_or_default();
        match method {
            "textDocument/didOpen" => {
                let text = doc["text"].as_str().ok_or(INVALID)?;
                self.docs.insert(
                    uri.to_owned(),
                    Document {
                        text: text.to_owned(),
                        version,
                        ..Document::default()
                    },
                );
            }
            "textDocument/didChange" => {
                let text = self.docs.get_mut(uri).ok_or(INVALID)?;
                let mut next = text.text.clone();
                for edit in p["contentChanges"].as_array().ok_or(INVALID)? {
                    let replacement = edit["text"].as_str().ok_or(INVALID)?;
                    if let Some(range) = edit.get("range") {
                        let start = offset(&next, &range["start"]).ok_or(INVALID)?;
                        let end = offset(&next, &range["end"]).ok_or(INVALID)?;
                        if start > end {
                            return Err(INVALID);
                        }
                        next.replace_range(start..end, replacement);
                    } else {
                        replacement.clone_into(&mut next);
                    }
                }
                text.text = next;
                text.version = version;
                text.external.clear();
            }
            "textDocument/didClose" => {
                self.docs.remove(uri);
                self.workspace.close(uri);
                self.workspace.outbox.push(json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"diagnostics":[]}}));
            }
            "textDocument/didSave" => (),
            "textDocument/codeLens" => return Ok(self.lens(uri)),
            _ => return self.request(uri, method, p),
        }
        self.invalidate(uri, method == "textDocument/didOpen");
        self.refresh(Some(uri));
        Ok(Value::Null)
    }

    fn refresh(&mut self, changed: Option<&str>) {
        let mut files = Vec::new();
        let updates = self
            .docs
            .iter()
            .filter_map(|(uri, doc)| {
                let diagnostics = self.diagnostics(uri, &doc.text, &mut files);
                (changed == Some(uri.as_str()) || diagnostics != doc.diagnostics)
                    .then(|| (uri.clone(), diagnostics))
            })
            .collect::<Vec<_>>();
        self.workspace.track(files);
        for (uri, diagnostics) in updates {
            if let Some(doc) = self.docs.get_mut(&uri) {
                doc.diagnostics = diagnostics;
                doc.pending =
                    !doc.diagnostics.is_empty() && !self.workspace.settings.delay.is_zero();
                if !doc.pending {
                    self.workspace.outbox.push(doc.publish(&uri));
                }
            }
        }
        self.deadline = self
            .docs
            .values()
            .any(|d| d.pending)
            .then(|| Instant::now() + self.workspace.settings.delay);
    }
}

impl Document {
    pub(super) fn publish(&self, uri: &str) -> Value {
        let diagnostics: Vec<_> = self.diagnostics.iter().chain(&self.external).collect();
        json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"version":self.version,"diagnostics":diagnostics}})
    }
}

pub(super) fn offset(src: &str, pos: &Value) -> Option<usize> {
    let line = usize::try_from(pos["line"].as_u64()?).ok()?;
    let mut units = pos["character"].as_u64()?;
    let start = if line == 0 {
        0
    } else {
        src.match_indices('\n').nth(line - 1)?.0 + 1
    };
    let mut byte = start;
    for c in src[start..].chars() {
        if units == 0 || matches!(c, '\n' | '\r') {
            break;
        }
        units = units.checked_sub(c.len_utf16() as u64)?;
        byte += c.len_utf8();
    }
    Some(byte)
}

fn position(src: &str, byte: usize) -> Value {
    let before = &src[..src.floor_char_boundary(byte)];
    let tail = before.rsplit('\n').next().unwrap_or_default();
    json!({"line":before.matches('\n').count(),"character":tail.trim_end_matches('\r').encode_utf16().count()})
}
pub(super) fn range(src: &str, start: usize, end: usize) -> Value {
    json!({"start":position(src,start),"end":position(src,end)})
}

impl Session {
    fn diagnostics(&self, uri: &str, src: &str, files: &mut Vec<PathBuf>) -> Vec<Value> {
        if self.workspace.dynamic {
            files.extend(path(uri));
        }
        let parsed = self.parse_document(uri, src);
        if !parsed.diagnostics.is_empty() {
            return parsed.diagnostics.iter().map(|d|json!({"severity":1,"source":"cue","message":d.message,"range":range(src,d.span.start as usize,d.span.end as usize)})).collect();
        }
        let mut ctx = cuecue::Context::new();
        let package = match self.package(uri, src) {
            Ok(p) => p,
            Err(err) => {
                return vec![
                    json!({"severity":1,"source":"cue","message":err.message(),"range":range(src,0,0)}),
                ];
            }
        };
        if self.workspace.dynamic
            && let Some(inst) = &package.instance
        {
            let deps = inst.dependencies();
            files.extend(
                deps.files
                    .iter()
                    .chain(&deps.embedded)
                    .map(|p| package.root.join(p)),
            );
        }
        let display = if package.instance.is_some() {
            format!("./{}", package.key.rsplit('/').next().unwrap_or_default())
        } else {
            uri.to_owned()
        };
        let Err(err) = package
            .build(&mut ctx, src)
            .and_then(|v| ctx.validate(v, false))
        else {
            return vec![];
        };
        err.diagnostics
            .into_iter()
            .filter_map(|d| {
                let at = d.positions.iter().find_map(|s| {
                    let (line, col) = s
                        .strip_prefix(&display)?
                        .strip_prefix(':')?
                        .split_once(':')?;
                    let line = line.parse::<usize>().ok()?.checked_sub(1)?;
                    let start = offset(src, &json!({"line":line,"character":0}))?;
                    start.checked_add(col.parse::<usize>().ok()?.checked_sub(1)?)
                });
                if at.is_none() && !d.positions.is_empty() {
                    return None;
                }
                let at = at.unwrap_or(0).min(src.len());
                Some(json!({"severity":1,"source":"cue","message":d.msg,"range":range(src,at,at)}))
            })
            .collect()
    }
}

fn format(src: &str) -> Value {
    let Ok(new) = cuecue_format::format_source(src, &cuecue_format::FormatOptions::default())
    else {
        return Value::Null;
    };
    if new == src
        || !cuecue_syntax::parse_file(&new, cuecue_syntax::FileId(0))
            .diagnostics
            .is_empty()
    {
        return Value::Null;
    }
    diff(src, &new)
}

pub(super) fn diff(src: &str, new: &str) -> Value {
    let edits = cuecue_tools::text_edits(src, new);
    if edits.is_empty() {
        return Value::Null;
    }
    Value::Array(
        edits
            .into_iter()
            .map(|(r, text)| json!({"range":range(src,r.start,r.end),"newText":text}))
            .collect(),
    )
}

fn symbols(file: &SourceFile<'_>, src: &str, decls: &[NodeId]) -> Vec<Value> {
    decls.iter().filter_map(|&node|{
        let Node::Field(field)=file.tree.node(node) else{return None};
        let label=field.label?;
        let (name,_)=astutil::label_name(&file.tree,label).ok()?;
        let start=file.tree.pos(label).offset()? as usize;
        let selection=range(src,start,start+name.len());
        let children=match file.tree.node(field.value?){
            Node::Struct{elts,..}=>symbols(file,src,elts),
            _=>vec![]
        };
        Some(json!({"name":name,"kind":8,"range":selection,"selectionRange":selection,"children":children}))
    }).collect()
}

impl Session {
    fn request(&self, uri: &str, method: &str, p: &Value) -> Reply {
        let src = &self.docs.get(uri).ok_or(INVALID)?.text;
        match method {
            "textDocument/codeAction" => return Ok(self.actions(uri, p)),
            "textDocument/formatting" => return Ok(format(src)),
            "textDocument/documentSymbol" => {
                let (file, _, _) = SourceFile::parse_partial(src, None);
                return Ok(Value::Array(symbols(&file, src, file.decls())));
            }
            "textDocument/completion"
            | "textDocument/definition"
            | "textDocument/references"
            | "textDocument/hover"
            | "textDocument/prepareRename"
            | "textDocument/rename" => (),
            _ => return Err(UNKNOWN),
        }
        let at = offset(src, &p["position"]).ok_or(INVALID)?;
        if matches!(method, "textDocument/completion" | "textDocument/hover") {
            return Ok(self.source_query(uri, src, at, method == "textDocument/hover"));
        }
        if method == "textDocument/rename" && !p["newName"].is_string() {
            return Err(INVALID);
        }
        Ok(self
            .package(uri, src)
            .ok()
            .and_then(|package| self.navigate(&package, src, at, method, p))
            .unwrap_or(Value::Null))
    }
}
