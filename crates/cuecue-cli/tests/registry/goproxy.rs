//! A Go module proxy serving a script's `.gomodproxy` directory, ported from go-internal's
//! `goproxytest` (which Go's `TestScript` sets up): `GOPROXY` points at it. It serves the
//! `list`, `.info`, `.mod` and `@latest` endpoints; `.zip`, which only `go` itself fetches,
//! is not served.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cuecue_registry::server::{Request, Response, Server};

/// Starts the proxy if `work` has a `.gomodproxy` directory: its environment and server.
pub(crate) fn setup(work: &Path) -> Result<Option<(super::Env, Server)>, String> {
    let dir = work.join(".gomodproxy");
    if !dir.is_dir() {
        return Ok(None);
    }
    let mods = mod_list(&dir)?;
    let server = Server::listen(
        "127.0.0.1:0",
        Arc::new(move |req: &Request| handle(&dir, &mods, req)),
    )
    .map_err(|e| format!("cannot start Go proxy: {e}"))?;
    let host = server.addr();
    let env = vec![
        ("GONOSUMDB".to_owned(), "*".to_owned()),
        ("GOPROXY".to_owned(), format!("http://{host}/mod")),
    ];
    Ok(Some((env, server)))
}

/// `readModList`: the module versions the directory holds, by `<path>_<version>` name.
fn mod_list(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        let name = if let Some(n) = name.strip_suffix(".txt") {
            n.to_owned()
        } else if let Some(n) = name.strip_suffix(".txtar") {
            n.to_owned()
        } else if e.path().is_dir() {
            name
        } else {
            continue;
        };
        let Some(i) = name.rfind("_v") else { continue };
        let path = unescape(&name[..i].replace('_', "/"))
            .ok_or_else(|| format!("cannot decode module path in {name:?}"))?;
        let vers = unescape(&name[i + 1..])
            .ok_or_else(|| format!("cannot decode module version in {name:?}"))?;
        out.push((path, vers));
    }
    Ok(out)
}

fn handle(dir: &Path, mods: &[(String, String)], req: &Request) -> Response {
    let Some(path) = req.path.strip_prefix("/mod/") else {
        return not_found();
    };
    if let Some(enc) = path.strip_suffix("/@latest") {
        let Some(m) = unescape(enc) else {
            return not_found();
        };
        let best = mods
            .iter()
            .filter(|(p, _)| *p == m)
            .map(|(_, v)| v.as_str())
            .max_by(|a, b| semver_cmp(a, b));
        return match best.and_then(|v| file(dir, &m, v, ".info")) {
            Some(b) => body(b),
            None => not_found(),
        };
    }
    let Some((enc, file_name)) = path.split_once("/@v/") else {
        return not_found();
    };
    let Some(m) = unescape(enc) else {
        return not_found();
    };
    if file_name == "list" {
        let mut list = String::new();
        for (_, v) in mods.iter().filter(|(p, _)| *p == m) {
            list.push_str(v);
            list.push('\n');
        }
        return if list.is_empty() {
            not_found()
        } else {
            body(list.into_bytes())
        };
    }
    let Some((vers, ext)) = file_name.rsplit_once('.') else {
        return not_found();
    };
    let Some(vers) = unescape(vers) else {
        return not_found();
    };
    match ext {
        "info" | "mod" => match file(dir, &m, &vers, &format!(".{ext}")) {
            Some(b) => body(b),
            None => not_found(),
        },
        _ => not_found(),
    }
}

/// File `name` of the archive of module `path` at `vers`: a `.txtar`/`.txt` archive or a
/// directory (`readArchive`).
fn file(dir: &Path, path: &str, vers: &str, name: &str) -> Option<Vec<u8>> {
    let base: PathBuf = dir.join(format!(
        "{}_{}",
        escape(path).replace('/', "_"),
        escape(vers)
    ));
    for ext in ["txtar", "txt"] {
        if let Ok(text) = fs::read_to_string(base.with_extension(ext)) {
            return txtar_file(&text, name);
        }
    }
    fs::read(base.join(name)).ok()
}

/// File `name` of a txtar archive.
fn txtar_file(text: &str, name: &str) -> Option<Vec<u8>> {
    let mut cur: Option<&str> = None;
    let mut out = String::new();
    let mut found = false;
    for line in text.split_inclusive('\n') {
        let l = line.trim_end_matches('\n');
        if let Some(n) = l.strip_prefix("-- ").and_then(|r| r.strip_suffix(" --")) {
            if found {
                break;
            }
            cur = Some(n.trim());
            found = cur == Some(name);
            continue;
        }
        if found && cur.is_some() {
            out.push_str(line);
        }
    }
    found.then(|| out.into_bytes())
}

/// `module.EscapePath`: upper-case letters as `!` and the lower-case letter.
fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('!');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// `module.UnescapePath`; `None` for an invalid escape.
fn unescape(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut bang = false;
    for c in s.chars() {
        if bang {
            if !c.is_ascii_lowercase() {
                return None;
            }
            out.push(c.to_ascii_uppercase());
            bang = false;
        } else if c == '!' {
            bang = true;
        } else if c.is_ascii_uppercase() {
            return None;
        } else {
            out.push(c);
        }
    }
    (!bang).then_some(out)
}

/// `semver.Compare` for `vMAJOR.MINOR.PATCH[-pre]` versions.
fn semver_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |v: &str| {
        let v = v.trim_start_matches('v');
        let (core, pre) = v.split_once('-').map_or((v, None), |(c, p)| (c, Some(p)));
        let nums: Vec<u64> = core.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        (nums, pre.map(str::to_owned))
    };
    let (an, ap) = parse(a);
    let (bn, bp) = parse(b);
    an.cmp(&bn).then_with(|| match (ap, bp) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    })
}

fn body(b: Vec<u8>) -> Response {
    let mut r = Response::ok();
    r.body = b;
    r
}

/// `http.NotFound`.
fn not_found() -> Response {
    Response::text(404, "404 page not found")
}
