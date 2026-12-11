//! A tiny in-process OCI registry (enough of the distribution API for `cue mod publish` and for
//! reading), with optional bearer-token auth.

#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::panic,
    clippy::format_push_string,
    clippy::too_many_lines,
    clippy::missing_panics_doc
)]

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Default)]
pub struct Store {
    pub blobs: HashMap<String, Vec<u8>>,
    /// (repo, tag or digest) → (manifest bytes, media type)
    pub manifests: HashMap<(String, String), (Vec<u8>, String)>,
    pub tags: HashMap<String, Vec<String>>,
    uploads: u64,
    /// Every request line received.
    pub log: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Auth {
    /// Tokens accepted as `Bearer <t>`.
    pub tokens: Vec<String>,
    /// `user:pass` required on the token endpoint, if any.
    pub basic: Option<String>,
}

pub struct Server {
    pub addr: String,
    pub store: Arc<Mutex<Store>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn digest(b: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(b))
}

impl Server {
    pub fn start(auth: Option<Auth>) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let store = Arc::new(Mutex::new(Store::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (s2, st2, a2) = (store.clone(), stop.clone(), addr.clone());
        let handle = std::thread::spawn(move || {
            for conn in l.incoming() {
                if st2.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let (s3, a3, auth) = (s2.clone(), a2.clone(), auth.clone());
                std::thread::spawn(move || {
                    let _ = handle(conn, &s3, &a3, auth.as_ref());
                });
            }
        });
        Server {
            addr,
            store,
            stop,
            handle: Some(handle),
        }
    }

    /// Publishes a module the way `cue mod publish` does: zip + module file + scratch config.
    pub fn publish(&self, repo: &str, tag: &str, zip: &[u8], modfile: &[u8]) -> String {
        let mut s = self.store.lock().unwrap();
        let config = b"{}".to_vec();
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {"mediaType": "application/vnd.cue.module.v1+json", "digest": digest(&config), "size": 2},
            "layers": [
                {"mediaType": "application/zip", "digest": digest(zip), "size": zip.len()},
                {"mediaType": "application/vnd.cue.modulefile.v1", "digest": digest(modfile), "size": modfile.len()},
            ],
        });
        let mb = serde_json::to_vec(&manifest).unwrap();
        s.blobs.insert(digest(&config), config);
        s.blobs.insert(digest(zip), zip.to_vec());
        s.blobs.insert(digest(modfile), modfile.to_vec());
        s.manifests.insert(
            (repo.into(), tag.into()),
            (
                mb.clone(),
                "application/vnd.oci.image.manifest.v1+json".into(),
            ),
        );
        s.tags.entry(repo.into()).or_default().push(tag.into());
        digest(zip)
    }

    pub fn log(&self) -> Vec<String> {
        self.store.lock().unwrap().log.clone()
    }
}

fn respond(
    w: &mut TcpStream,
    status: u16,
    headers: &[(&str, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut h = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    w.write_all(h.as_bytes())?;
    w.write_all(body)?;
    w.flush()
}

fn err(w: &mut TcpStream, status: u16, code: &str) -> std::io::Result<()> {
    let body = format!(r#"{{"errors":[{{"code":"{code}","message":"{code}"}}]}}"#);
    respond(
        w,
        status,
        &[("Content-Type", "application/json".into())],
        body.as_bytes(),
    )
}

fn handle(
    mut conn: TcpStream,
    store: &Mutex<Store>,
    addr: &str,
    auth: Option<&Auth>,
) -> std::io::Result<()> {
    let mut r = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or("").to_owned(),
        parts.next().unwrap_or("").to_owned(),
    );
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    store.lock().unwrap().log.push(format!(
        "{method} {target} auth={}",
        headers.get("authorization").cloned().unwrap_or_default()
    ));
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));

    if let Some(a) = auth {
        if path == "/token" {
            if let Some(b) = &a.basic {
                use base64::Engine as _;
                let want = format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(b)
                );
                if headers.get("authorization") != Some(&want) {
                    return err(&mut conn, 401, "UNAUTHORIZED");
                }
            }
            let tok = a.tokens.first().cloned().unwrap_or_default();
            return respond(
                &mut conn,
                200,
                &[],
                format!(r#"{{"token":"{tok}","expires_in":300}}"#).as_bytes(),
            );
        }
        let ok = headers
            .get("authorization")
            .is_some_and(|h| a.tokens.iter().any(|t| *h == format!("Bearer {t}")));
        if !ok {
            let ch = format!(r#"Bearer realm="http://{addr}/token",service="mock""#);
            let body = br#"{"errors":[{"code":"UNAUTHORIZED","message":"auth required"}]}"#;
            return respond(&mut conn, 401, &[("WWW-Authenticate", ch)], body);
        }
    }

    if path == "/v2/" {
        return respond(&mut conn, 200, &[], b"{}");
    }
    if let Some(n) = path.strip_prefix("/upload/") {
        let _ = n;
        let d = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("digest="))
            .unwrap_or("")
            .replace("%3A", ":");
        if digest(&body) != d {
            return err(&mut conn, 400, "DIGEST_INVALID");
        }
        store.lock().unwrap().blobs.insert(d, body);
        return respond(&mut conn, 201, &[], b"");
    }
    let Some(rest) = path.strip_prefix("/v2/") else {
        return err(&mut conn, 404, "NOT_FOUND");
    };
    if let Some(repo) = rest.strip_suffix("/blobs/uploads/") {
        let mut s = store.lock().unwrap();
        s.uploads += 1;
        let loc = format!("/upload/{}?repo={repo}", s.uploads);
        return respond(&mut conn, 202, &[("Location", loc)], b"");
    }
    if let Some(repo) = rest.strip_suffix("/tags/list") {
        let s = store.lock().unwrap();
        let Some(tags) = s.tags.get(repo) else {
            return err(&mut conn, 404, "NAME_UNKNOWN");
        };
        let body = serde_json::to_vec(&serde_json::json!({"name": repo, "tags": tags})).unwrap();
        return respond(
            &mut conn,
            200,
            &[("Content-Type", "application/json".into())],
            &body,
        );
    }
    if let Some((repo, d)) = rest.split_once("/blobs/") {
        let _ = repo;
        let s = store.lock().unwrap();
        let Some(b) = s.blobs.get(d) else {
            return err(&mut conn, 404, "BLOB_UNKNOWN");
        };
        let hdr = [
            ("Docker-Content-Digest", d.to_owned()),
            ("Content-Type", "application/octet-stream".into()),
        ];
        if method == "HEAD" {
            let h = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nDocker-Content-Digest: {d}\r\nConnection: close\r\n\r\n",
                b.len()
            );
            return conn.write_all(h.as_bytes());
        }
        return respond(&mut conn, 200, &hdr, b);
    }
    if let Some((repo, reference)) = rest.split_once("/manifests/") {
        let mut s = store.lock().unwrap();
        if method == "PUT" {
            let mt = headers.get("content-type").cloned().unwrap_or_default();
            let d = digest(&body);
            s.manifests
                .insert((repo.into(), d.clone()), (body.clone(), mt.clone()));
            if !reference.starts_with("sha256:") {
                s.manifests
                    .insert((repo.into(), reference.into()), (body, mt));
                s.tags
                    .entry(repo.into())
                    .or_default()
                    .push(reference.into());
            }
            return respond(&mut conn, 201, &[("Docker-Content-Digest", d)], b"");
        }
        let Some((b, mt)) = s
            .manifests
            .get(&(repo.to_owned(), reference.to_owned()))
            .cloned()
        else {
            return err(&mut conn, 404, "MANIFEST_UNKNOWN");
        };
        let hdr = [("Docker-Content-Digest", digest(&b)), ("Content-Type", mt)];
        if method == "HEAD" {
            let h = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nDocker-Content-Digest: {}\r\nContent-Type: {}\r\nConnection: close\r\n\r\n",
                b.len(),
                hdr[0].1,
                hdr[1].1
            );
            return conn.write_all(h.as_bytes());
        }
        return respond(&mut conn, 200, &hdr, &b);
    }
    err(&mut conn, 404, "NOT_FOUND")
}

pub fn tempdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cuecue-registry-{name}-{}", std::process::id()));
    if d.exists() {
        make_writable(&d);
        std::fs::remove_dir_all(&d).unwrap();
    }
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn make_writable(d: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755));
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                make_writable(&e.path());
            }
        }
    }
}

pub fn make_zip(files: &[(&str, &str)]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in files {
        w.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(body.as_bytes()).unwrap();
    }
    w.finish().unwrap().into_inner()
}
