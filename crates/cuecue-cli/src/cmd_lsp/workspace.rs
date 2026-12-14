//! Workspace folders, per-folder client options and watched file registrations.
use super::{
    package::{Package, path},
    settings::Settings,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const WATCH: &str = "workspace/didChangeWatchedFiles";
const CONFIG: &str = "workspace/didChangeConfiguration";

/// Dependencies of the current set of open documents.
#[derive(Default)]
pub(super) struct WatchInputs {
    pub files: Vec<PathBuf>,
    pub embeds: BTreeSet<PathBuf>,
}

impl WatchInputs {
    pub(super) fn add_package(&mut self, package: &Package) {
        let Some(inst) = &package.instance else {
            return;
        };
        let deps = inst.dependencies();
        self.files.extend(
            deps.files
                .iter()
                .chain(&deps.ignored_files)
                .chain(&deps.embedded)
                .map(|file| package.root.join(file)),
        );
        self.embeds
            .extend(deps.embed_patterns.iter().map(|pat| package.root.join(pat)));
    }
}

#[derive(Default)]
pub(super) struct Workspace {
    folders: BTreeMap<PathBuf, Folder>,
    initial: Vec<(PathBuf, String)>,
    auto: bool,
    pub settings: Settings,
    supports_progress: bool,
    initial_errors: Option<String>,
    configuration: bool,
    register_configuration: bool,
    pub dynamic: bool,
    next_id: u64,
    pending: BTreeMap<u64, Option<PathBuf>>,
    files: BTreeSet<PathBuf>,
    modules: BTreeSet<PathBuf>,
    embeds: BTreeSet<PathBuf>,
    patterns: BTreeSet<String>,
    generation: u64,
    dirty: bool,
    pending_end: Option<Value>,
    pub outbox: Vec<Value>,
}

struct Folder {
    uri: String,
    canonical: PathBuf,
    subdirs: bool,
}

fn folder_path(uri: &str) -> Result<PathBuf, String> {
    let raw = uri.strip_prefix("file://").unwrap_or(uri);
    let decoded = cuecue_stdlib::net::path_unescape(raw)
        .map_err(|e| format!("invalid WorkspaceFolder.URI: {}", e.message()))?;
    Ok(Path::new("/").join(decoded.as_ref()))
}

impl Workspace {
    pub(super) fn request(&mut self, method: &str, params: &Value) -> u64 {
        self.next_id += 1;
        self.outbox
            .push(json!({"jsonrpc":"2.0","id":self.next_id,"method":method,"params":params}));
        self.next_id
    }

    pub(super) fn log(&mut self, level: u8, message: &str) {
        self.outbox.push(json!({"jsonrpc":"2.0","method":"window/logMessage","params":{"type":level,"message":message}}));
    }

    fn error(&mut self, message: &str) {
        self.outbox.push(json!({"jsonrpc":"2.0","method":"window/showMessage","params":{"type":1,"message":message}}));
    }

    fn validate(&mut self, uris: Vec<String>) -> Result<Vec<(PathBuf, String)>, String> {
        let mut valid = Vec::new();
        for uri in uris {
            if uri.is_empty() {
                return Err("empty WorkspaceFolder.URI".into());
            }
            if uri.starts_with("file://") {
                valid.push((folder_path(&uri)?, uri));
            } else {
                self.log(2, &format!("skip adding virtual folder {uri:?}"));
            }
        }
        Ok(valid)
    }

    pub(super) fn initialize(&mut self, p: &Value) -> Result<(), String> {
        let caps = &p["capabilities"]["workspace"];
        self.dynamic = caps["didChangeWatchedFiles"]["dynamicRegistration"] == true;
        self.configuration = caps["configuration"] == true;
        self.register_configuration =
            self.configuration && caps["didChangeConfiguration"]["dynamicRegistration"] == true;
        self.auto = p["clientInfo"]["name"] == "Visual Studio Code";
        self.supports_progress = p["capabilities"]["window"]["workDoneProgress"] == true;
        self.initial_errors = self.settings.apply(&p["initializationOptions"]);
        let mut uris = folder_uris(&p["workspaceFolders"]);
        if uris.is_empty()
            && let Some(root) = p["rootUri"].as_str().filter(|s| !s.is_empty())
        {
            uris.push(root.to_owned());
        }
        self.initial = self.validate(uris)?;
        Ok(())
    }

    pub(super) fn register_configuration(&mut self) {
        if let Some(err) = self.initial_errors.take() {
            self.error(&format!("Invalid settings: {err}"));
        }
        if self.register_configuration {
            self.request(
                "client/registerCapability",
                &json!({"registrations":[{"id":CONFIG,"method":CONFIG}]}),
            );
        }
    }

    pub(super) fn initialized(&mut self) {
        let folders = std::mem::take(&mut self.initial);
        self.add(folders);
    }

    pub(super) fn change(&mut self, event: &Value) {
        for uri in folder_uris(&event["removed"]) {
            if uri.starts_with("file://")
                && let Ok(dir) = folder_path(&uri)
                && self.folders.remove(&dir).is_some()
            {
                self.pending.retain(|_, key| key.as_ref() != Some(&dir));
                self.log(5, &format!("Workspace folder removed: {uri}"));
            }
        }
        match self.validate(folder_uris(&event["added"])) {
            Ok(valid) => self.add(valid),
            Err(err) => self.error(&err),
        }
    }

    fn add(&mut self, uris: Vec<(PathBuf, String)>) {
        let mut failures = String::new();
        for (dir, uri) in uris {
            let canonical = match dir.canonicalize() {
                Ok(p) => p,
                Err(err) => {
                    use std::fmt::Write as _;
                    let reason = crate::os_err(&err);
                    let _ = writeln!(
                        failures,
                        "failed to load view for {uri}: stat {}: {reason}",
                        dir.display()
                    );
                    continue;
                }
            };
            let existing = self
                .folders
                .iter()
                .find(|(p, f)| **p == dir || f.canonical == canonical)
                .map(|(p, _)| p.clone());
            let key = if let Some(key) = existing {
                key
            } else {
                self.log(5, &format!("Workspace folder added: {uri}"));
                self.folders.insert(
                    dir.clone(),
                    Folder {
                        uri,
                        canonical,
                        subdirs: self.settings.subdirs.unwrap_or(self.auto),
                    },
                );
                dir
            };
            if self.configuration {
                self.fetch(Some(key));
            }
        }
        if failures.is_empty() {
            self.dirty = true;
        } else {
            self.error(&format!("Error loading workspace folders:\n{failures}"));
        }
    }

    fn fetch(&mut self, dir: Option<PathBuf>) {
        let mut item = json!({"section":"cuelsp"});
        if let Some(key) = &dir {
            item["scopeUri"] = json!(self.folders[key].uri);
        }
        // A later configuration request supersedes a pending reply.
        self.pending.retain(|_, scope| scope != &dir);
        let id = self.request("workspace/configuration", &json!({"items":[item]}));
        self.pending.insert(id, dir);
    }

    pub(super) fn configure(&mut self) {
        if self.configuration {
            self.pending.clear();
            self.fetch(None);
        }
    }

    pub(super) fn response(&mut self, msg: &Value) {
        let Some(scope) = msg["id"].as_u64().and_then(|id| self.pending.remove(&id)) else {
            return;
        };
        if let Some(err) = msg["error"]["message"].as_str() {
            let uri = scope
                .as_ref()
                .and_then(|p| self.folders.get(p))
                .map_or("", |f| &f.uri);
            self.error(&format!(
                "failed to get workspace configuration from client ({uri}): {err}"
            ));
        } else {
            let mut settings = self.settings;
            for options in msg["result"].as_array().into_iter().flatten() {
                if let Some(err) = settings.apply(options) {
                    self.error(&format!("Invalid settings: {err}"));
                }
            }
            if let Some(dir) = scope {
                if let Some(folder) = self.folders.get_mut(&dir) {
                    folder.subdirs = settings.subdirs.unwrap_or(self.auto);
                }
            } else {
                self.settings = settings;
                for dir in self.folders.keys().cloned().collect::<Vec<_>>() {
                    self.fetch(Some(dir));
                }
            }
        }
        self.dirty = true;
    }

    pub(super) fn track(&mut self, inputs: WatchInputs) {
        if !self.dynamic {
            return;
        }
        if self.embeds != inputs.embeds {
            self.embeds = inputs.embeds;
            self.dirty = true;
        }
        for file in inputs.files {
            if !self.files.contains(&file) {
                if let Some(root) = module_root(&file) {
                    self.modules.insert(root.to_owned());
                }
                self.files.insert(file);
                self.dirty = true;
            }
        }
    }

    pub(super) fn close(&mut self, uri: &str) {
        if let Some(file) = path(uri)
            && !file.exists()
        {
            self.dirty |= self.files.remove(&file);
        }
    }

    pub(super) fn disk_changes(&mut self, changes: &Value) {
        for change in changes.as_array().into_iter().flatten() {
            let Some(file) = change["uri"].as_str().and_then(path) else {
                continue;
            };
            if change["type"] == 3 {
                self.dirty = true;
                self.files.retain(|p| !p.starts_with(&file));
                self.modules
                    .retain(|m| !m.join("cue.mod/module.cue").starts_with(&file));
            } else if file.ends_with("cue.mod/module.cue")
                && let Some(root) = file.ancestors().nth(2)
                && self.files.iter().any(|f| f.starts_with(root))
            {
                self.dirty |= self.modules.insert(root.to_owned());
            }
        }
    }

    pub(super) fn finish(&mut self, progress: Option<Progress>, method: &str) {
        if let Some(p) = progress {
            if !self.pending.is_empty()
                && matches!(
                    method,
                    "initialized" | CONFIG | "workspace/didChangeWorkspaceFolders"
                )
            {
                if let Some(previous) = self.pending_end.replace(p.end) {
                    self.outbox.push(previous);
                }
            } else {
                self.outbox.push(p.end);
            }
        }
        if !self.pending.is_empty() {
            return;
        }
        if let Some(end) = self.pending_end.take() {
            self.outbox.push(end);
        }
        if !self.dynamic || !std::mem::take(&mut self.dirty) {
            return;
        }
        self.update();
    }

    fn update(&mut self) {
        // An embed can have any extension. Keep its original pattern so
        // new matches also trigger a refresh.
        let mut patterns: BTreeSet<_> = self
            .embeds
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        if !self.folders.is_empty() {
            patterns.insert("**/*.{cue,json,yaml,yml}".to_owned());
        }
        if self.folders.values().any(|f| f.subdirs) {
            let mut watch = |dir: &Path| {
                if self
                    .folders
                    .iter()
                    .any(|(root, f)| f.subdirs && dir.starts_with(root))
                {
                    patterns.insert(dir.to_string_lossy().replace('\\', "/"));
                }
            };
            for root in &self.modules {
                watch(root);
                watch(&root.join("cue.mod"));
            }
            for file in &self.files {
                if let Some(dir) = file.parent() {
                    watch(dir);
                    if let Some(root) = dir.ancestors().find(|p| self.modules.contains(*p)) {
                        for parent in dir.ancestors().skip(1).take_while(|p| p.starts_with(root)) {
                            watch(parent);
                        }
                    }
                }
            }
        }
        if self.patterns == patterns {
            return;
        }
        self.patterns = patterns;
        let old = self.generation;
        self.generation += 1;
        let watchers: Vec<_> = self
            .patterns
            .iter()
            .map(|pattern| json!({"globPattern":pattern,"kind":7}))
            .collect();
        let id = |generation| format!("{WATCH}-{generation}");
        self.request("client/registerCapability",&json!({"registrations":[{"id":id(self.generation),"method":WATCH,"registerOptions":{"watchers":watchers}}]}));
        if old > 0 {
            self.request(
                "client/unregisterCapability",
                &json!({"unregisterations":[{"id":id(old),"method":WATCH}]}),
            );
        }
    }
}

fn module_root(file: &Path) -> Option<&Path> {
    file.ancestors()
        .skip(1)
        .find(|p| p.join("cue.mod/module.cue").is_file())
}

fn folder_uris(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| f["uri"].as_str().unwrap_or_default().to_owned())
        .collect()
}

pub(super) struct Progress {
    pub id: Option<u64>,
    pub begin: Value,
    pub end: Value,
}

impl Workspace {
    pub(super) fn progress(&mut self, method: &str) -> Option<Progress> {
        if !self.settings.verbose {
            return None;
        }
        let (cause, message) = match method {
            "initialized" | "workspace/didChangeWorkspaceFolders" => (
                "initial workspace load",
                "Calculating diagnostics for initial workspace load...",
            ),
            "workspace/didChangeConfiguration" => {
                ("changed configuration", "Calculating diagnostics...")
            }
            method => {
                let cause = match method {
                    "textDocument/didOpen" => "opened files",
                    "textDocument/didChange" => "changed files",
                    "textDocument/didClose" => "close files",
                    "textDocument/didSave" => "saved files",
                    WATCH => "files changed on disk",
                    _ => return None,
                };
                (cause, "Calculating file diagnostics...")
            }
        };
        if !self.supports_progress {
            let show = |level: u8, text: &str| json!({"jsonrpc":"2.0","method":"window/showMessage","params":{"type":level,"message":text}});
            return Some(Progress {
                id: None,
                begin: show(4, message),
                end: show(3, "Done."),
            });
        }
        let token = (self.next_id + 1).to_string();
        let id = self.request("window/workDoneProgress/create", &json!({"token":token}));
        let report = |value: Value| json!({"jsonrpc":"2.0","method":"$/progress","params":{"token":token,"value":value}});
        Some(Progress {
            id: Some(id),
            begin: report(
                json!({"kind":"begin","title":format!("diagnosing {cause}"),"message":message}),
            ),
            end: report(json!({"kind":"end","message":"Done."})),
        })
    }
}
