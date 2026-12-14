//! `ocimem` with immutable tags, served as `ociserver` does.

use std::collections::{BTreeMap, HashMap};

use serde_json::json;

use super::{Request, Response};
use crate::oci::sha256_digest as digest;

/// A check run before each repository access: `Err` refuses it.
pub type AccessCheck = Box<dyn Fn(&str) -> Result<(), OciError> + Send + Sync>;

/// Called with repository and tag before a manifest is pushed under a tag.
pub type TagHook = Box<dyn Fn(&str, &str) + Send + Sync>;

/// An in-memory registry (`ocimem` with immutable tags).
#[derive(Default)]
pub struct Memory {
    /// repository → its tags, blobs and manifests.
    pub repos: BTreeMap<String, Repo>,
    /// `ocifilter.ReadOnly`.
    pub read_only: bool,
    /// Every backend call except the ping fails with this code and message.
    pub fail_with: Option<(String, String)>,
    /// `ocifilter.AccessChecker`.
    pub access: Option<AccessCheck>,
    /// Sees each tagged manifest push.
    pub on_tag: Option<TagHook>,
    /// Blob uploads in progress: id → (repository, content so far).
    uploads: HashMap<String, (String, Vec<u8>)>,
    /// Uploads started so far, for their ids.
    upload_count: u64,
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memory")
            .field("repos", &self.repos.keys())
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

/// A repository's content.
#[derive(Debug, Default)]
pub struct Repo {
    /// tag → manifest digest.
    pub tags: BTreeMap<String, String>,
    /// digest → (media type, content).
    pub blobs: HashMap<String, (String, Vec<u8>)>,
    /// digest → (media type, content).
    pub manifests: HashMap<String, (String, Vec<u8>)>,
}

/// An OCI error: wire code, message and HTTP status (`ociregistry.MarshalError`).
#[derive(Debug)]
pub struct OciError {
    code: String,
    message: String,
}

impl OciError {
    /// An error with wire `code` (empty for a plain HTTP error) and `message`.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        OciError {
            code: code.to_owned(),
            message: message.into(),
        }
    }

    /// `errorStatuses`, else the status an HTTP-only error carries, else 500.
    pub fn status(&self) -> u16 {
        match self.code.as_str() {
            "BLOB_UNKNOWN"
            | "BLOB_UPLOAD_UNKNOWN"
            | "MANIFEST_BLOB_UNKNOWN"
            | "MANIFEST_UNKNOWN"
            | "NAME_UNKNOWN"
            | "PAGE_NOT_FOUND" => 404,
            "DIGEST_INVALID" | "MANIFEST_INVALID" | "NAME_INVALID" | "SIZE_INVALID"
            | "UNSUPPORTED" | "BAD_REQUEST" => 400,
            "BLOB_UPLOAD_INVALID" | "RANGE_INVALID" => 416,
            "UNAUTHORIZED" => 401,
            "DENIED" => 403,
            "METHOD_NOT_ALLOWED" => 405,
            "TOOMANYREQUESTS" => 429,
            _ => 500,
        }
    }

    /// The JSON body. Errors carrying only an HTTP status have code `UNKNOWN`.
    pub(super) fn body(&self) -> Vec<u8> {
        let code = match self.code.as_str() {
            "PAGE_NOT_FOUND" | "BAD_REQUEST" | "METHOD_NOT_ALLOWED" | "" => "UNKNOWN",
            c => c,
        };
        let mut e = serde_json::Map::new();
        e.insert("code".into(), code.into());
        if !self.message.is_empty() {
            e.insert("message".into(), self.message.clone().into());
        }
        serde_json::to_vec(&json!({ "errors": [e] })).unwrap_or_default()
    }
}

fn manifest_unknown() -> OciError {
    OciError::new("MANIFEST_UNKNOWN", "manifest unknown to registry")
}
fn name_unknown() -> OciError {
    OciError::new("NAME_UNKNOWN", "repository name not known to registry")
}
fn name_invalid() -> OciError {
    OciError::new("NAME_INVALID", "invalid repository name")
}
pub(super) fn method_not_allowed() -> OciError {
    OciError::new(
        "METHOD_NOT_ALLOWED",
        "405 Method Not Allowed: method not allowed",
    )
}

/// Whether `name` is a valid repository name: `/`-separated components matching
/// `[a-z0-9]+(?:(?:[._]|__|[-]+)[a-z0-9]+)*`.
fn valid_repo(name: &str) -> bool {
    name.split('/').all(|comp| {
        let b = comp.as_bytes();
        let alnum = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
        if !b.first().is_some_and(alnum) || !b.last().is_some_and(alnum) {
            return false;
        }
        b.split(alnum)
            .filter(|sep| !sep.is_empty())
            .all(|sep| matches!(sep, b"." | b"_" | b"__") || sep.iter().all(|&c| c == b'-'))
    })
}

fn valid_digest(d: &str) -> bool {
    d.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

fn valid_tag(t: &str) -> bool {
    let b = t.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

impl Memory {
    /// `ociserver` over this store.
    pub fn serve(&mut self, req: &Request) -> Response {
        oci(self, req)
    }
}

/// `ociserver` over `ocimem`, read-only (`ocifilter.ReadOnly`) or not, behind the access check
/// (`ocifilter.AccessChecker`), or over a backend failing every call.
fn oci(reg: &mut Memory, req: &Request) -> Response {
    let ping = req.path == "/v2" || req.path == "/v2/";
    let res = match &reg.fail_with {
        Some(e) if !ping => Err(OciError::new(&e.0, e.1.clone())),
        _ => match write_result(reg, req) {
            Some(r) => r,
            None => oci_result(reg, req),
        },
    };
    match res {
        Ok(r) => r,
        Err(e) => {
            let r = Response::error(&e);
            if req.path.trim_end_matches('/') == "/v2"
                || e.code == "NAME_UNKNOWN" && !req.path.starts_with("/v2/")
            {
                r.header("Docker-Distribution-API-Version", "registry/2.0")
            } else {
                r
            }
        }
    }
}

/// `ocifilter.AccessChecker`: whether the access check lets `repo` through.
fn acl(reg: &Memory, repo: &str) -> Result<(), OciError> {
    reg.access.as_ref().map_or(Ok(()), |check| check(repo))
}

/// The write side of `ociserver` over `ocimem` with immutable tags: blob uploads (single POST,
/// or POST then PATCH/PUT) and manifest pushes. `None` when the request is not a write, or the
/// registry is read-only.
fn write_result(reg: &mut Memory, req: &Request) -> Option<Result<Response, OciError>> {
    if reg.read_only {
        return None;
    }
    let path = req.path.strip_prefix("/v2/")?;
    let q = |k: &str| {
        req.query
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    if let Some((repo, id)) = path.split_once("/blobs/uploads/") {
        let repo = repo.to_owned();
        return Some(upload(reg, req, &repo, id, q("digest")));
    }
    if req.method != "PUT" {
        return None;
    }
    let (repo, reference) = path.rsplit_once("/manifests/")?;
    let (repo, reference) = (repo.to_owned(), reference.to_owned());
    Some(push_manifest(reg, req, &repo, &reference))
}

fn upload(
    reg: &mut Memory,
    req: &Request,
    repo: &str,
    id: &str,
    digest: Option<&str>,
) -> Result<Response, OciError> {
    if !valid_repo(repo) {
        return Err(name_invalid());
    }
    acl(reg, repo)?;
    let location = |id: &str| format!("/v2/{repo}/blobs/uploads/{id}");
    match (req.method.as_str(), id) {
        ("POST", "") => {
            if let Some(d) = digest {
                // Single-POST upload.
                let d = d.to_owned();
                return put_blob(reg, repo, &d, req.body.clone());
            }
            reg.upload_count += 1;
            let id = reg.upload_count.to_string();
            reg.uploads
                .insert(id.clone(), (repo.to_owned(), Vec::new()));
            Ok(Response {
                status: 202,
                ..Response::ok()
            }
            .header("Location", location(&id))
            .header("Range", "0-0")
            .header("OCI-Chunk-Min-Length", "0"))
        }
        ("PATCH" | "PUT", id) if !id.is_empty() => {
            let data = reg
                .uploads
                .get_mut(id)
                .filter(|(r, _)| r == repo)
                .map(|(_, d)| d)
                .ok_or_else(|| {
                    OciError::new("BLOB_UPLOAD_UNKNOWN", "blob upload unknown to registry")
                })?;
            data.extend_from_slice(&req.body);
            if req.method == "PATCH" {
                let n = data.len();
                return Ok(Response {
                    status: 202,
                    ..Response::ok()
                }
                .header("Location", location(id))
                .header("Range", format!("0-{}", n.saturating_sub(1))));
            }
            let (_, data) = reg.uploads.remove(id).unwrap_or_default();
            let d = digest.unwrap_or_default().to_owned();
            put_blob(reg, repo, &d, data)
        }
        _ => Err(method_not_allowed()),
    }
}

/// `ocimem.PushBlob`: stores `data` if it has digest `d`.
fn put_blob(reg: &mut Memory, repo: &str, d: &str, data: Vec<u8>) -> Result<Response, OciError> {
    if !valid_digest(d) || digest(&data) != d {
        return Err(OciError::new(
            "DIGEST_INVALID",
            "provided digest did not match uploaded content",
        ));
    }
    reg.repos
        .entry(repo.to_owned())
        .or_default()
        .blobs
        .insert(d.to_owned(), ("application/octet-stream".to_owned(), data));
    Ok(Response {
        status: 201,
        ..Response::ok()
    }
    .header("Location", format!("/v2/{repo}/blobs/{d}"))
    .header("Docker-Content-Digest", d))
}

/// `handleManifestPut` over `ocimem.PushManifest` with immutable tags.
fn push_manifest(
    reg: &mut Memory,
    req: &Request,
    repo: &str,
    reference: &str,
) -> Result<Response, OciError> {
    if !valid_repo(repo) {
        return Err(name_invalid());
    }
    acl(reg, repo)?;
    let media_type = req
        .header("Content-Type")
        .unwrap_or("application/octet-stream")
        .to_owned();
    let data = req.body.clone();
    let d = digest(&data);
    let tag = if valid_digest(reference) {
        if reference != d {
            return Err(OciError::new(
                "DIGEST_INVALID",
                "provided digest did not match uploaded content",
            ));
        }
        None
    } else if valid_tag(reference) {
        Some(reference.to_owned())
    } else {
        return Err(OciError::new(
            "PAGE_NOT_FOUND",
            "404 Not Found: page not found",
        ));
    };
    if let (Some(t), Some(on_tag)) = (&tag, &reg.on_tag) {
        on_tag(repo, t);
    }
    let r = reg.repos.entry(repo.to_owned()).or_default();
    if let Some(t) = &tag
        && let Some(cur) = r.tags.get(t)
    {
        if *cur != d {
            return Err(OciError::new(
                "DENIED",
                "requested access to the resource is denied: cannot overwrite tag",
            ));
        }
        if r.manifests
            .get(cur)
            .is_some_and(|(mt, _)| *mt != media_type)
        {
            return Err(OciError::new(
                "DENIED",
                "requested access to the resource is denied: mismatched media type",
            ));
        }
    } else {
        // `checkManifestReferences`: the config and layers must already be there.
        let v: serde_json::Value = serde_json::from_slice(&data)
            .map_err(|e| OciError::new("", format!("invalid manifest: {e}")))?;
        let mut refs = vec![("config".to_owned(), v.get("config").cloned())];
        for (i, l) in v
            .get("layers")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            refs.push((format!("layers[{i}]"), Some(l.clone())));
        }
        for (name, desc) in refs {
            let Some(desc) = desc else { continue };
            let bd = desc
                .get("digest")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if !r.blobs.contains_key(bd) {
                return Err(OciError::new(
                    "",
                    format!("invalid manifest: blob for {name} not found"),
                ));
            }
        }
        r.manifests.insert(d.clone(), (media_type, data));
        if let Some(t) = tag {
            r.tags.insert(t, d.clone());
        }
    }
    Ok(Response {
        status: 201,
        ..Response::ok()
    }
    .header("Location", format!("/v2/{repo}/manifests/{d}"))
    .header("Docker-Content-Digest", d))
}

fn oci_result(reg: &Memory, req: &Request) -> Result<Response, OciError> {
    let method = req.method.as_str();
    let not_allowed = method_not_allowed;
    let not_found = || OciError::new("PAGE_NOT_FOUND", "404 Not Found: page not found");
    if req.path == "/v2" || req.path == "/v2/" {
        return Ok(Response::ok().header("Docker-Distribution-API-Version", "registry/2.0"));
    }
    let Some(path) = req.path.strip_prefix("/v2/") else {
        return Err(OciError::new("NAME_UNKNOWN", "unknown URL path"));
    };
    let (path, last) = path.rsplit_once('/').ok_or_else(not_found)?;
    let (repo_name, kind) = path.rsplit_once('/').ok_or_else(not_found)?;
    let check_repo = || {
        if valid_repo(repo_name) {
            Ok(())
        } else {
            Err(name_invalid())
        }
    };
    // `ocifilter.AccessChecker`.
    let access = || -> Result<&Repo, OciError> {
        acl(reg, repo_name)?;
        reg.repos.get(repo_name).ok_or_else(name_unknown)
    };
    match kind {
        "blobs" => {
            if !valid_digest(last) {
                return Err(OciError::new("DIGEST_INVALID", "badly formed digest"));
            }
            check_repo()?;
            if !matches!(method, "GET" | "HEAD") {
                return Err(not_allowed());
            }
            let (mt, b) = access()?
                .blobs
                .get(last)
                .ok_or_else(|| OciError::new("BLOB_UNKNOWN", "blob unknown to registry"))?;
            let mut r = Response::ok()
                .header("Content-Length", b.len().to_string())
                .header("Docker-Content-Digest", last);
            if method == "GET" {
                r = r.header("Content-Type", mt.as_str());
                r.body.clone_from(b);
            } else {
                r = r.header("Accept-Ranges", "bytes");
            }
            Ok(r)
        }
        "manifests" => {
            check_repo()?;
            let (is_digest, is_tag) = (valid_digest(last), valid_tag(last));
            if !is_digest && !is_tag {
                return Err(not_found());
            }
            if !matches!(method, "GET" | "HEAD") {
                return Err(not_allowed());
            }
            let repo = access()?;
            let d = if is_digest {
                last.to_owned()
            } else {
                repo.tags.get(last).cloned().ok_or_else(manifest_unknown)?
            };
            let (mt, b) = repo.manifests.get(&d).ok_or_else(manifest_unknown)?;
            let mut r = Response::ok()
                .header("Docker-Content-Digest", d.as_str())
                .header("Content-Type", mt.as_str())
                .header("Content-Length", b.len().to_string());
            r.body.clone_from(b);
            Ok(r)
        }
        "tags" if last == "list" => tags_list(reg, req, repo_name),
        _ => Err(not_found()),
    }
}

/// `handleTagsList`: the tags after `last`, at most `n` of them, with a `Link` to the rest.
fn tags_list(reg: &Memory, req: &Request, repo_name: &str) -> Result<Response, OciError> {
    let mut n: i64 = -1;
    let mut after = String::new();
    for (k, v) in &req.query {
        match k.as_str() {
            "n" if n == -1 => {
                n = v.parse().map_err(|_| {
                    OciError::new(
                        "BAD_REQUEST",
                        "400 Bad Request: query parameter n is not a valid integer",
                    )
                })?;
            }
            "last" if after.is_empty() => after.clone_from(v),
            _ => {}
        }
    }
    if req.method != "GET" {
        return Err(method_not_allowed());
    }
    if !valid_repo(repo_name) {
        return Err(name_invalid());
    }
    let mut tags = Vec::new();
    let mut link = None;
    if n != 0 {
        acl(reg, repo_name)?;
        let repo = reg.repos.get(repo_name).ok_or_else(name_unknown)?;
        for t in repo.tags.keys().filter(|t| after.as_str() < t.as_str()) {
            if n > 0 && i64::try_from(tags.len()).unwrap_or(i64::MAX) >= n {
                link = Some(format!(
                    "<{}?last={}&n={n}>;rel=\"next\"",
                    req.path,
                    tags.last().map_or("", |s: &String| s.as_str())
                ));
                break;
            }
            tags.push(t.clone());
        }
    }
    let msg = serde_json::to_vec(&json!({"name": repo_name, "tags": tags})).unwrap_or_default();
    let mut r = Response::ok();
    if let Some(l) = link {
        r = r.header("Link", l);
    }
    r = r.header("Content-Length", msg.len().to_string());
    r.body = msg;
    Ok(r)
}
