//! Editor lifecycle for external validators. The editor must explicitly
//! execute the code lens before any repository data is sent.
use super::{
    connection::{self, Event, Job},
    package::path,
    profile::Profile,
    session::{Frame, Reply, Session, range},
    wire,
};
use cuecue_tools::{SourceFile, astutil};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;

pub(super) const COMMAND: &str = "cuelsp.externalvalidate";

pub(super) struct Validators {
    pub profile: Profile,
    pub tx: SyncSender<Frame>,
    pub repos: BTreeMap<PathBuf, Repository>,
}

pub(super) struct Repository {
    jobs: SyncSender<Job>,
    request: u64,
    dirty: bool,
    pending: bool,
    versions: BTreeMap<String, (String, i64)>,
}

fn root(uri: &str) -> Option<PathBuf> {
    let file = path(uri)?;
    file.ancestors()
        .skip(1)
        .find(|p| p.join(".git").is_dir())
        .map(Path::to_owned)
}

impl Session {
    fn refresh_lenses(&mut self) {
        self.workspace
            .request("workspace/codeLens/refresh", &Value::Null);
    }

    pub(super) fn invalidate(&mut self, uri: &str, open: bool) {
        let Some(validators) = &mut self.validators else {
            return;
        };
        let Some(dir) = root(uri) else {
            return;
        };
        if let Some(repo) = validators.repos.get_mut(&dir) {
            repo.pending = false;
            if !std::mem::replace(&mut repo.dirty, true) {
                self.refresh_lenses();
            }
        } else if open {
            let tx = validators.tx.clone();
            let key = dir.clone();
            let Ok(jobs) = connection::start(validators.profile.clone(), move |event| {
                tx.send(Frame::Validator(key.clone(), event)).is_ok()
            }) else {
                return;
            };
            validators.repos.insert(
                dir,
                Repository {
                    jobs,
                    request: 0,
                    dirty: true,
                    pending: false,
                    versions: BTreeMap::new(),
                },
            );
            self.refresh_lenses();
        }
    }

    pub(super) fn lens(&self, uri: &str) -> Value {
        if self.docs.contains_key(uri)
            && let Some(v) = &self.validators
            && let Some(dir) = root(uri)
            && v.repos.get(&dir).is_some_and(|r| r.dirty)
        {
            return json!([{"range":range("",0,0),"command":{"title":"Run external validators","command":COMMAND,"arguments":[uri]}}]);
        }
        Value::Null
    }

    pub(super) fn execute(&mut self, p: &Value) -> Reply {
        if p["command"] != COMMAND {
            return Err((
                -32601,
                "JSON RPC method not found: \"ExecuteCommand\" not yet implemented".into(),
            ));
        }
        let args = p["arguments"].as_array().map_or(&[][..], Vec::as_slice);
        let [arg] = args else {
            return Err((
                0,
                format!("unexpected argument count. Expected 1, got {}", args.len()).into(),
            ));
        };
        if arg.is_null() {
            return Ok(Value::Null);
        }
        let Some(uri) = arg.as_str() else {
            let kind = match arg {
                Value::Bool(_) => "bool",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
                Value::Number(_) => "number",
                _ => "null",
            };
            return Err((0,format!("json: cannot unmarshal {kind} into Go value of type protocol.DocumentURI: JSON value must be string type").into()));
        };
        if !uri.is_empty() && !uri.starts_with("file://") {
            return Err((0, format!("DocumentURI scheme is not 'file': {uri}").into()));
        }
        if let Some(raw) = uri.strip_prefix("file://") {
            cuecue_stdlib::net::path_unescape(raw)
                .map_err(|e| (0, e.message().to_owned().into()))?;
        }
        if self.docs.contains_key(uri)
            && let Some(v) = &mut self.validators
            && let Some(dir) = root(uri)
            && let Some(repo) = v.repos.get_mut(&dir)
        {
            let id = repo.request + 1;
            let mut versions = BTreeMap::new();
            let mut overlays = BTreeMap::new();
            for (file, doc) in &self.docs {
                let Some(full) = path(file) else { continue };
                let Ok(relative) = full.strip_prefix(&dir) else {
                    continue;
                };
                let Some(name) = relative.to_str() else {
                    continue;
                };
                versions.insert(name.to_owned(), (file.clone(), doc.version));
                overlays.insert(relative.to_owned(), doc.text.clone());
            }
            repo.jobs
                .try_send(Job {
                    id,
                    root: dir,
                    overlays,
                })
                .map_err(|_| (0, "validator busy".into()))?;
            repo.request = id;
            repo.pending = true;
            for (file, _) in repo.versions.values() {
                if let Some(doc) = self.docs.get_mut(file)
                    && !doc.external.is_empty()
                {
                    doc.external.clear();
                    self.workspace.outbox.push(doc.publish(file));
                }
            }
            repo.versions = versions;
        }
        Ok(Value::Null)
    }

    pub(super) fn validator_event(&mut self, dir: &Path, event: Event) {
        let Some(repo) = self.validators.as_mut().and_then(|v| v.repos.get_mut(dir)) else {
            return;
        };
        match event {
            Event::Dirty | Event::Reply(wire::Message::Changed) => {
                if !std::mem::replace(&mut repo.dirty, true) {
                    self.refresh_lenses();
                }
            }
            Event::Failed(id, reason) if id == repo.request => {
                repo.pending = false;
                self.workspace
                    .log(5, &format!("external validation failed: {reason}"));
                if !std::mem::replace(&mut repo.dirty, true) {
                    self.refresh_lenses();
                }
            }
            Event::Sent(id, open) if id == repo.request => {
                repo.versions.retain(|name, _| open.contains(name));
                if std::mem::take(&mut repo.pending) && std::mem::take(&mut repo.dirty) {
                    self.refresh_lenses();
                }
            }
            Event::Reply(wire::Message::Result(id, errors)) if id == repo.request.to_string() => {
                let mut by_file = BTreeMap::<_, Vec<_>>::new();
                for error in &errors {
                    for (name, offset) in &error.coordinates {
                        if let Some(key) = repo.versions.get(name) {
                            by_file
                                .entry(key)
                                .or_default()
                                .push((*offset, &error.message));
                        }
                    }
                }
                for ((uri, version), positions) in by_file {
                    let Some(doc) = self.docs.get_mut(uri) else {
                        continue;
                    };
                    if doc.version != *version {
                        continue;
                    }
                    let (file, _, _) = SourceFile::parse_partial(&doc.text, None);
                    for (offset, message) in positions {
                        if !doc.text.is_char_boundary(offset) {
                            continue;
                        }
                        let r = token_range(&file, &doc.text, offset);
                        doc.external
                            .push(json!({"range":r,"message":message,"severity":1,"source":"cue"}));
                    }
                    self.workspace.outbox.push(doc.publish(uri));
                }
            }
            Event::Reply(wire::Message::Finished(id)) if id == repo.request.to_string() => {
                repo.pending = false;
            }
            _ => (),
        }
    }
}

// Use the smallest syntax node enclosing a byte offset. In whitespace,
// prefer the next token if only the file itself matched.
fn token_range(file: &SourceFile<'_>, src: &str, at: usize) -> Value {
    let mut best = None;
    let mut next = None;
    file.tree.walk(
        file.root,
        &mut |tree, node| {
            let Some(start) = tree.pos(node).offset().map(|n| n as usize) else {
                return true;
            };
            let Some(end) = astutil::end_pos(tree, node).offset().map(|n| n as usize) else {
                return true;
            };
            if start > at && next.is_none() {
                next = Some((start, end));
            }
            if (start..end).contains(&at) {
                if node != file.root {
                    best = Some((start, end));
                }
                true
            } else {
                false
            }
        },
        &mut |_, _| {},
    );
    let (start, end) = best.or(next).unwrap_or((0, src.len()));
    range(src, start, end)
}
