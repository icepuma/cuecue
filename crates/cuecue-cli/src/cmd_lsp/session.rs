//! JSON-RPC framing and per-editor document overlays.
use cuecue_format::{Node, NodeId};
use cuecue_tools::{SourceFile, astutil};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};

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
struct Session {
    state: State,
    docs: HashMap<String, String>,
}

type Reply = Result<Value, (i32, &'static str)>;
const INVALID: (i32, &str) = (-32602, "Invalid params");
const UNKNOWN: (i32, &str) = (-32601, "Method not found");

pub(super) fn run(reader: impl Read, mut out: impl Write) -> io::Result<()> {
    let mut input = BufReader::new(reader);
    let mut session = Session::default();
    while let Some(body) = read(&mut input)? {
        let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
            send(
                &mut out,
                &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            )?;
            continue;
        };
        let Some(method) = msg["method"].as_str() else {
            if msg.get("result").is_none() && msg.get("error").is_none() {
                send(
                    &mut out,
                    &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}}),
                )?;
            }
            continue;
        };
        if method == "exit" {
            break;
        }
        let reply = session.handle(method, &msg["params"]);
        if let Some(id) = msg.get("id") {
            let response = match reply {
                Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                Err((code, message)) => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
                }
            };
            send(&mut out, &response)?;
        } else if let Ok(notification) = reply
            && !notification.is_null()
        {
            send(&mut out, &notification)?;
        }
    }
    Ok(())
}

impl Session {
    fn handle(&mut self, method: &str, p: &Value) -> Reply {
        match (&self.state, method) {
            (State::New, "initialize") => {
                self.state = State::Starting;
                let rename = if p.pointer("/capabilities/textDocument/rename/prepareSupport")
                    == Some(&Value::Bool(true))
                {
                    json!({"prepareProvider":true})
                } else {
                    json!(true)
                };
                return Ok(json!({"serverInfo":{"name":"cuelsp","version":"v0.18.0"},
                    "capabilities":{"textDocumentSync":{"change":2,"openClose":true,"save":{"includeText":false}},
                    "documentFormattingProvider":true,"documentSymbolProvider":true,
                    "definitionProvider":true,"referencesProvider":true,"renameProvider":rename,
                    "hoverProvider":true,"completionProvider":{"triggerCharacters":["."]}}}));
            }
            (State::Starting, "initialized") => {
                self.state = State::Ready;
                return Ok(Value::Null);
            }
            (State::Ready | State::Starting, "shutdown") => {
                self.state = State::Shutdown;
                return Ok(Value::Null);
            }
            (State::Shutdown, _) | (_, "initialize") => return Err((-32600, "Invalid Request")),
            (State::Ready, _) => (),
            _ => return Err((-32002, "Server not initialized")),
        }
        if !method.starts_with("textDocument/") {
            return Err(UNKNOWN);
        }
        let doc = &p["textDocument"];
        let uri = doc["uri"].as_str().ok_or(INVALID)?;
        let diagnostics = match method {
            "textDocument/didOpen" => {
                let text = doc["text"].as_str().ok_or(INVALID)?;
                self.docs.insert(uri.to_owned(), text.to_owned());
                diagnostics(uri, text)
            }
            "textDocument/didChange" => {
                let text = self.docs.get_mut(uri).ok_or(INVALID)?;
                let mut next = text.clone();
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
                *text = next;
                diagnostics(uri, text)
            }
            "textDocument/didClose" => {
                self.docs.remove(uri);
                vec![]
            }
            "textDocument/didSave" => return Ok(Value::Null),
            _ => return request(self.docs.get(uri).ok_or(INVALID)?, uri, method, p),
        };
        Ok(
            json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":uri,"version":doc["version"],"diagnostics":diagnostics}}),
        )
    }
}

fn offset(src: &str, pos: &Value) -> Option<usize> {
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
fn range(src: &str, start: usize, end: usize) -> Value {
    json!({"start":position(src,start),"end":position(src,end)})
}

fn diagnostics(uri: &str, src: &str) -> Vec<Value> {
    let parsed = cuecue_syntax::parse_file(src, cuecue_syntax::FileId(0));
    if !parsed.diagnostics.is_empty() {
        return parsed.diagnostics.iter().map(|d|json!({"severity":1,"source":"cue","message":d.message,"range":range(src,d.span.start as usize,d.span.end as usize)})).collect();
    }
    let mut ctx = cuecue::Context::new();
    let Err(err) = ctx
        .compile_source(uri, src)
        .and_then(|v| ctx.validate(v, false))
    else {
        return vec![];
    };
    err.diagnostics
        .into_iter()
        .map(|d| {
            let at = d
                .positions
                .iter()
                .find_map(|s| {
                    let (line, col) = s.strip_prefix(uri)?.strip_prefix(':')?.split_once(':')?;
                    let line = line.parse::<usize>().ok()?.checked_sub(1)?;
                    let start = offset(src, &json!({"line":line,"character":0}))?;
                    start.checked_add(col.parse::<usize>().ok()?.checked_sub(1)?)
                })
                .unwrap_or(0);
            json!({"severity":1,"source":"cue","message":d.msg,"range":range(src,at,at)})
        })
        .collect()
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
    let prefix = src
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let suffix = src[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    json!([{"range":range(src,prefix,src.len()-suffix),"newText":new[prefix..new.len()-suffix]}])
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

fn request(src: &str, uri: &str, method: &str, p: &Value) -> Reply {
    if method == "textDocument/formatting" {
        return Ok(format(src));
    }
    let (file, _, _) = SourceFile::parse_partial(src, None);
    if method == "textDocument/documentSymbol" {
        return Ok(Value::Array(symbols(&file, src, file.decls())));
    }
    let at = offset(src, &p["position"]).ok_or(INVALID)?;
    if method == "textDocument/completion" {
        return Ok(completion(src, at));
    }
    let mut identifiers = Vec::new();
    let mut labels = HashMap::new();
    file.tree.walk(
        file.root,
        &mut |tree, node| {
            if let Node::Field(f) = tree.node(node)
                && let (Some(label), Some(value)) = (f.label, f.value)
            {
                labels.insert(label, value);
            }
            if let Some(name) = astutil::ident_name(tree, node)
                && let Some(byte) = tree.pos(node).offset()
            {
                identifiers.push((node, byte as usize, name.len()));
            }
            true
        },
        &mut |_, _| {},
    );
    let target = |id| labels.get(&id).copied().or_else(|| file.refs.node(id));
    let Some(&(id, start, len)) = identifiers
        .iter()
        .find(|(_, s, n)| (*s..=*s + *n).contains(&at))
    else {
        return Ok(Value::Null);
    };
    let Some(value) = target(id) else {
        return Ok(Value::Null);
    };
    let Some((&label, _)) = labels.iter().find(|(_, v)| **v == value) else {
        return Ok(Value::Null);
    };
    match method {
        "textDocument/prepareRename" => Ok(range(src, start, start + len)),
        "textDocument/hover" => {
            let name = &src[start..start + len];
            let mut ctx = cuecue::Context::new();
            let Ok(root) = ctx.compile_source(uri, src) else {
                return Ok(Value::Null);
            };
            let Some(v) = ctx.lookup_field(root, name) else {
                return Ok(Value::Null);
            };
            let text = ctx.print(v, &cuecue::PrintOptions::default());
            Ok(
                json!({"contents":{"kind":"markdown","value":format!("```cue\n{name}: {}\n```",text.trim())},"range":range(src,start,start+len)}),
            )
        }
        "textDocument/definition" | "textDocument/references" | "textDocument/rename" => {
            let rename = method == "textDocument/rename";
            let name = p["newName"].as_str().unwrap_or_default();
            if rename && !cuecue_syntax::literal::is_valid_ident(name) {
                return Err(INVALID);
            }
            let mut edits = vec![];
            for (node, s, n) in identifiers {
                if target(node) != Some(value) {
                    continue;
                }
                let r = range(src, s, s + n);
                if rename {
                    edits.push(json!({"range":r,"newText":name}));
                } else if (method == "textDocument/definition" && node == label)
                    || (method == "textDocument/references"
                        && (node != label || p["context"]["includeDeclaration"] == true))
                {
                    edits.push(json!({"range":r,"uri":uri}));
                }
            }
            if rename {
                Ok(json!({"changes":{(uri):edits}}))
            } else {
                Ok(Value::Array(edits))
            }
        }
        _ => Err(UNKNOWN),
    }
}

fn completion(src: &str, at: usize) -> Value {
    let selector = src[..at]
        .rsplit(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '#')))
        .next()
        .unwrap_or_default();
    let mut ctx = cuecue::Context::new();
    let mut text = src.to_owned();
    if selector.ends_with('.') {
        text.insert(at, '_');
    }
    let Ok(mut root) = ctx.compile_source("completion.cue", &text) else {
        return json!([]);
    };
    if let Some((path, _)) = selector.rsplit_once('.') {
        for name in path.split('.') {
            let Some(next) = ctx.lookup_field(root, name) else {
                return json!([]);
            };
            root = next;
        }
    }
    Value::Array(
        ctx.fields(root)
            .into_iter()
            .map(|f| json!({"label":f.selector,"kind":5,"documentation":f.doc}))
            .collect(),
    )
}
