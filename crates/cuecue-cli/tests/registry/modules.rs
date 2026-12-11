//! The registry's content: modules read from a `_registry` directory and pushed as OCI images
//! (Go's `modregistrytest.New` and `modzip.Create`), and the `auth.json` gate.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::Path;

use cuecue_registry::{ModFile, Version};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const MODULE_ARTIFACT_TYPE: &str = "application/vnd.cue.module.v1+json";
const MODULE_FILE_MEDIA_TYPE: &str = "application/vnd.cue.modulefile.v1";
const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// A module directory's files: path relative to the module root, then contents.
type Files = Vec<(String, Vec<u8>)>;

/// `modregistrytest.AuthConfig`.
#[derive(Default)]
pub(super) struct Auth {
    pub(super) username: String,
    pub(super) password: String,
    pub(super) bearer_token: String,
    pub(super) use_token_server: bool,
    pub(super) acl: Option<(Vec<Regex>, Vec<Regex>)>,
    pub(super) use_401_instead_of_403: bool,
}

/// An in-memory registry (`ocimem` with immutable tags) holding the uploaded modules.
#[derive(Default)]
pub(super) struct Registry {
    /// repository → (tags → manifest digest, blobs and manifests by digest).
    pub(super) repos: BTreeMap<String, Repo>,
    pub(super) auth: Option<Auth>,
    /// `ocifilter.ReadOnly`, as for the `_registry` directories.
    pub(super) read_only: bool,
    /// `memregistry -error`: every backend call fails with this code and message.
    pub(super) fail_with: Option<(String, String)>,
    /// Blob uploads in progress: id → (repository, content so far).
    pub(super) uploads: HashMap<String, (String, Vec<u8>)>,
    /// Uploads started so far, for their ids.
    pub(super) upload_count: u64,
}

impl Registry {
    /// `memregistry`: an empty writable registry (`ocimem` with immutable tags), optionally
    /// behind basic auth or failing every call.
    pub(super) fn memory(
        auth: Option<(String, String)>,
        fail_with: Option<(String, String)>,
    ) -> Self {
        Registry {
            auth: auth.map(|(username, password)| Auth {
                username,
                password,
                ..Auth::default()
            }),
            fail_with,
            ..Registry::default()
        }
    }
}

#[derive(Default)]
pub(super) struct Repo {
    pub(super) tags: BTreeMap<String, String>,
    /// digest → (media type, content).
    pub(super) blobs: HashMap<String, (String, Vec<u8>)>,
    pub(super) manifests: HashMap<String, (String, Vec<u8>)>,
}

pub(super) fn digest(b: &[u8]) -> String {
    let h = Sha256::digest(b);
    let mut s = String::from("sha256:");
    for x in h {
        let _ = write!(s, "{x:02x}");
    }
    s
}

impl Registry {
    /// `modregistrytest.New`: uploads the modules in `dir` (one `path_vers` directory each,
    /// slashes in the path replaced by underscores), under `prefix`.
    pub(super) fn load(dir: &Path, prefix: &str) -> Result<Self, String> {
        let mut reg = Registry {
            read_only: true,
            ..Registry::default()
        };
        let mut auth_data = None;
        // modver directory → files (path relative to it, content).
        let mut modules: BTreeMap<String, Files> = BTreeMap::new();
        let mut all = Files::new();
        walk(dir, "", &mut all)?;
        for (path, data) in all {
            if path == "auth.json" {
                auth_data = Some(data);
                continue;
            }
            let Some((modver, rest)) = path.split_once('/') else {
                return Err(format!(
                    "invalid modules: registry should only contain directories, but found regular file {path:?}"
                ));
            };
            if rest == "_module_meta.json" {
                // ponytail: no script sets module metadata; add `Metadata.annotations` when one does.
                return Err("invalid modules: _module_meta.json is not supported".into());
            }
            modules
                .entry(modver.to_owned())
                .or_default()
                .push((rest.to_owned(), data));
        }
        let mut byver = BTreeMap::new();
        for (modver, files) in modules {
            let (v, mf) = init_module(&modver, &files).map_err(|e| {
                format!("invalid modules: cannot initialize module {modver:?}: {e}")
            })?;
            byver.insert(v.path().to_owned() + "@" + v.version(), (v, mf, files));
        }
        let keys: Vec<String> = byver.keys().cloned().collect();
        let mut pushed = HashSet::new();
        for k in keys {
            reg.push_depth_first(&byver, &k, prefix, &mut pushed)?;
        }
        if let Some(d) = auth_data {
            reg.auth = Some(parse_auth(&d).map_err(|e| format!("invalid auth.json: {e}"))?);
        }
        Ok(reg)
    }

    fn push_depth_first(
        &mut self,
        mods: &BTreeMap<String, (Version, ModFile, Files)>,
        key: &str,
        prefix: &str,
        pushed: &mut HashSet<String>,
    ) -> Result<(), String> {
        let Some((v, mf, files)) = mods.get(key) else {
            return Ok(());
        };
        for dep in mf.dep_versions() {
            self.push_depth_first(
                mods,
                &format!("{}@{}", dep.path(), dep.version()),
                prefix,
                pushed,
            )?;
        }
        if pushed.insert(key.to_owned()) {
            self.put_module(v, files, prefix)
                .map_err(|e| format!("cannot push modules: cannot put module {key:?}: {e}"))?;
        }
        Ok(())
    }

    /// `modregistry.Client.PutModuleWithMetadata`: the zip and module file as layers of an
    /// image manifest with the scratch module config, tagged with the version.
    fn put_module(
        &mut self,
        v: &Version,
        files: &[(String, Vec<u8>)],
        prefix: &str,
    ) -> Result<(), String> {
        let zip = create_zip(files).map_err(|e| format!("create zip: {e}"))?;
        let modfile = files
            .iter()
            .find(|(n, _)| n == "cue.mod/module.cue")
            .map_or_default(|(_, d)| d.clone());
        let base = v.base_path();
        let repo_name = if prefix.is_empty() {
            base.to_owned()
        } else {
            format!("{prefix}/{base}")
        };
        let repo = self.repos.entry(repo_name).or_default();
        let config = b"{}".to_vec();
        let desc =
            |mt: &str, b: &[u8]| json!({"mediaType": mt, "digest": digest(b), "size": b.len()});
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST_MEDIA_TYPE,
            "config": desc(MODULE_ARTIFACT_TYPE, &config),
            "layers": [desc("application/zip", &zip), desc(MODULE_FILE_MEDIA_TYPE, &modfile)],
        });
        let manifest = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
        let md = digest(&manifest);
        for (mt, b) in [
            (MODULE_ARTIFACT_TYPE, config),
            ("application/zip", zip),
            (MODULE_FILE_MEDIA_TYPE, modfile),
        ] {
            repo.blobs.insert(digest(&b), (mt.to_owned(), b));
        }
        if let Some(old) = repo.tags.get(v.version())
            && *old != md
        {
            return Err(format!(
                "cannot tag {v}: denied: requested access to the resource is denied"
            ));
        }
        repo.manifests
            .insert(md.clone(), (MANIFEST_MEDIA_TYPE.to_owned(), manifest));
        repo.tags.insert(v.version().to_owned(), md);
        Ok(())
    }
}

/// Lists the regular files below `dir` in lexical order, as `fs.WalkDir`.
/// Every file under `dir`, depth first in name order, with paths relative to `dir`.
fn walk(dir: &Path, rel: &str, out: &mut Files) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if e.path().is_dir() {
            walk(&e.path(), &path, out)?;
        } else {
            out.push((path, fs::read(e.path()).map_err(|e| e.to_string())?));
        }
    }
    Ok(())
}

/// `moduleContent.init`: the module version from `cue.mod/module.cue` and the directory name.
fn init_module(versdir: &str, files: &[(String, Vec<u8>)]) -> Result<(Version, ModFile), String> {
    let mut found = None;
    for (name, data) in files {
        if name != "cue.mod/module.cue" {
            continue;
        }
        let mf = ModFile::parse(data, name).map_err(|e| e.to_string())?;
        if found.is_some() {
            return Err("multiple module.cue files".into());
        }
        let q = mf.qualified_module();
        let root = q.split_once('@').map_or(q.as_str(), |(p, _)| p);
        let pre = root.replace('/', "_") + "_";
        let Some(vers) = versdir.strip_prefix(&pre) else {
            return Err(format!(
                "module path {q:?} in module.cue does not match directory {versdir:?}"
            ));
        };
        let v = Version::new(&q, vers).map_err(|e| format!("cannot make module version: {e}"))?;
        found = Some((v, mf));
    }
    found.ok_or_else(|| format!("no module.cue file found in {versdir:?}"))
}

/// `modzip.Create`: files sorted by depth then path, omitting vendored and submodule files,
/// `.hg_archival.txt` and `cue.mod/local-module.cue`.
fn create_zip(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut files: Vec<_> = files.iter().collect();
    files.sort_by(|(a, _), (b, _)| {
        a.matches('/')
            .count()
            .cmp(&b.matches('/').count())
            .then_with(|| a.cmp(b))
    });
    // Directories (with trailing slash) holding a cue.mod other than the root.
    let have_cue_mod: HashSet<String> =
        files.iter().filter_map(|(p, _)| split_cue_mod(p)).collect();
    let in_submodule = |p: &str| {
        let mut p = p;
        while let Some(i) = p.rfind('/') {
            if have_cue_mod.contains(&p[..=i]) {
                return true;
            }
            p = &p[..i];
        }
        false
    };
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for (p, data) in files {
        if p.starts_with("cue.mod/vendor/")
            || in_submodule(p)
            || p == ".hg_archival.txt"
            || p == "cue.mod/local-module.cue"
        {
            continue;
        }
        cuecue_registry::check_file_path(p).map_err(|e| e.to_string())?;
        w.start_file(p.as_str(), opts).map_err(|e| e.to_string())?;
        w.write_all(data).map_err(|e| e.to_string())?;
    }
    Ok(w.finish().map_err(|e| e.to_string())?.into_inner())
}

/// `splitCUEMod`: the directory (with trailing slash) holding the last `cue.mod` element of `p`,
/// if any. The root module's own `cue.mod` gives `""`.
fn split_cue_mod(p: &str) -> Option<String> {
    let parts: Vec<&str> = p.split('/').collect();
    let i = parts
        .iter()
        .rposition(|c| c.eq_ignore_ascii_case("cue.mod"))?;
    Some(parts[..i].iter().flat_map(|c| [*c, "/"]).collect())
}

fn parse_auth(data: &[u8]) -> Result<Auth, String> {
    let v: Value = serde_json::from_slice(data).map_err(|e| e.to_string())?;
    // Go's `encoding/json` matches field names case-insensitively.
    let get = |v: &Value, k: &str| -> Option<Value> {
        v.as_object()?
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    let s = |k: &str| {
        get(&v, k)
            .and_then(|x| x.as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    let b = |k: &str| get(&v, k).and_then(|x| x.as_bool()).unwrap_or_default();
    let acl = match get(&v, "acl") {
        Some(acl @ Value::Object(_)) => {
            let pats = |k: &str| -> Result<Vec<Regex>, String> {
                get(&acl, k)
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|p| {
                        Regex::new(p.as_str().unwrap_or_default())
                            .map_err(|e| format!("invalid regexp in ACL: {e}"))
                    })
                    .collect()
            };
            Some((pats("Allow")?, pats("Deny")?))
        }
        _ => None,
    };
    Ok(Auth {
        username: s("username"),
        password: s("password"),
        bearer_token: s("bearerToken"),
        use_token_server: b("useTokenServer"),
        acl,
        use_401_instead_of_403: b("always401"),
    })
}
