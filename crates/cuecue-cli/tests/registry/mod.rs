//! A local OCI registry serving the modules of a script's `_registry*` directories, ported from
//! Go's test fixture (`internal/cuetestscript`, `mod/modregistrytest`, and the parts of
//! `ociregistry`'s `ocimem`/`ociserver`/`ocifilter` it uses), so `cue mod tidy`, imports of
//! registry modules and `cue export` run against it as they do upstream.
//!
//! The registry is read-only, as `modregistrytest.New` makes it: it serves the ping, manifest,
//! blob and tag-list endpoints, with the optional `auth.json` gate.

mod goproxy;
mod modules;
mod server;

pub(crate) use goproxy::setup as goproxy;

use std::fs;
use std::path::Path;

use modules::Registry;
pub(crate) use server::Server;

/// Environment variables to set, as name and value.
type Env = Vec<(String, String)>;

/// Starts a server for each `_registry<id>` directory in `work` and returns the environment it
/// sets (`CUE_REGISTRY<id>`, `DEBUG_REGISTRY<id>_HOST`), as Go's `setupRegistries`.
pub(crate) fn setup(work: &Path) -> Result<(Env, Vec<Server>), String> {
    let mut env = Vec::new();
    let mut servers = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(work)
        .map_err(|e| format!("cannot read work directory: {e}"))?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_prefix("_registry") else {
            continue;
        };
        let side = |what: &str| fs::read_to_string(work.join(format!("_registry{id}_{what}")));
        let prefix = side("prefix").map_or_default(|s| s.trim().to_owned());
        // `_registry<id>_proxy` fronts the registry with an OCI proxy (`ociserver` over
        // `ociclient`), which serves the same content and errors; it needs no server of its own.
        if let Ok(p) = side("proxy")
            && !matches!(p.trim(), "1" | "t" | "T" | "true" | "TRUE" | "True")
            && !matches!(p.trim(), "0" | "f" | "F" | "false" | "FALSE" | "False")
        {
            return Err(format!(
                "invalid contents of proxy file {:?}: strconv.ParseBool: parsing {:?}: invalid syntax",
                work.join(format!("_registry{id}_proxy")).display(),
                p.trim()
            ));
        }
        let gzip = work.join(format!("_registry{id}_gzip")).exists();
        let reg = Registry::load(&entry.path(), &prefix)
            .map_err(|e| format!("cannot start test registry server: {e}"))?;
        let server = Server::start(reg, gzip)?;
        let host = server.host.clone();
        let reg_prefix = if prefix.is_empty() {
            String::new()
        } else {
            format!("/{prefix}")
        };
        env.push((
            format!("CUE_REGISTRY{id}"),
            format!("{host}{reg_prefix}+insecure"),
        ));
        env.push((format!("DEBUG_REGISTRY{id}_HOST"), host));
        servers.push(server);
    }
    Ok((env, servers))
}
