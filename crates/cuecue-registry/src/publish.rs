//! Publishing modules (Go's `modregistry.Client.PutModuleWithMetadata`), with the dry-run and
//! OCI image layout targets of `cue mod publish` (its `publishRegistryResolverShim`).

use crate::config::Location;
use crate::error::{Error, Result};
use crate::modfile::ModFile;
use crate::module::Version;
use crate::oci::sha256_digest;
use crate::registry::Registry;
use crate::semver;
use std::fmt::Write as _;
use std::io::Cursor;
use std::path::Path;

const MODULE_ARTIFACT_TYPE: &str = "application/vnd.cue.module.v1+json";
const MODULE_FILE_MEDIA_TYPE: &str = "application/vnd.cue.modulefile.v1";
const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// Where [`Registry::put_module`] writes the module.
#[derive(Clone, Copy, Debug)]
pub enum PublishTarget<'a> {
    /// Push to the registry `$CUE_REGISTRY` names.
    Registry,
    /// Do everything but write.
    DryRun,
    /// Write an OCI image layout into this directory, which must not exist.
    ImageLayout(&'a Path),
}

/// VCS details recorded as manifest annotations (`modregistry.Metadata`).
#[derive(Clone, Debug, Default)]
pub struct Metadata {
    pub vcs_type: String,
    pub vcs_commit: String,
    /// The commit time in Unix seconds; 0 for none.
    pub vcs_commit_time: i64,
}

/// Where a module went and what it held.
#[derive(Clone, Debug, Default)]
pub struct Published {
    pub host: String,
    pub insecure: bool,
    pub repository: String,
    pub tag: String,
    /// The manifest's digest.
    pub digest: String,
    /// The names in the module zip, in archive order.
    pub files: Vec<String>,
    /// The `index.json` written for [`PublishTarget::ImageLayout`].
    index: Vec<(String, String, usize)>,
}

impl Published {
    /// The reference as `ociref.Reference.String`: `host/repository:tag@digest`.
    pub fn reference(&self) -> String {
        format!("{}@{}", self.short_reference(), self.digest)
    }

    /// The reference without its digest (`cue mod publish`'s `shortString`).
    pub fn short_reference(&self) -> String {
        let mut s = String::new();
        if !self.host.is_empty() {
            let _ = write!(s, "{}/", self.host);
        }
        s.push_str(&self.repository);
        if !self.tag.is_empty() {
            let _ = write!(s, ":{}", self.tag);
        }
        s
    }
}

/// A module zip that passed `checkModule`.
struct Checked {
    mod_file: Vec<u8>,
    names: Vec<String>,
}

impl Registry {
    /// Publishes the module zip `zip` as version `mv`. Errors read as Go's.
    pub fn put_module(
        &self,
        mv: &Version,
        zip: &[u8],
        meta: Option<&Metadata>,
        target: PublishTarget<'_>,
    ) -> Result<Published> {
        let fail = |m: String| Error::Publish(format!("cannot put module \"{mv}\": {m}"));
        let checked = check_module(mv, zip).map_err(fail)?;
        // Go's publishRegistryShim records the tag locally for dry runs and
        // image layouts. Only a registry push constructs an OCI request.
        let loc = match target {
            PublishTarget::Registry => self.resolver().resolve_module(mv)?,
            PublishTarget::DryRun | PublishTarget::ImageLayout(_) => {
                self.resolver().resolve(mv.base_path(), mv.version())
            }
        }
        .ok_or_else(|| {
            fail(format!(
                "cannot resolve {} (version {:?}) to registry: no registry configured for module",
                mv.base_path(),
                mv.version()
            ))
        })?;
        let mut out = Published {
            host: loc.host.clone(),
            insecure: loc.insecure,
            files: checked.names.clone(),
            ..Published::default()
        };
        let put = Put {
            reg: self,
            loc: &loc,
            target,
        };
        put.module(mv, zip, &checked, meta, &mut out).map_err(|e| {
            Error::Publish(if loc.host.is_empty() {
                format!("cannot put module \"{mv}\": {e}")
            } else {
                format!(
                    "cannot put module \"{mv}\" to registry \"{}\": {e}",
                    loc.host
                )
            })
        })?;
        if let PublishTarget::ImageLayout(dir) = target {
            write_index(dir, &out.index)?;
        }
        Ok(out)
    }
}

/// `checkModule`: the zip checks, then the module file must name `mv`.
fn check_module(mv: &Version, zip: &[u8]) -> std::result::Result<Checked, String> {
    let mut z = ::zip::ZipArchive::new(Cursor::new(zip))
        .map_err(|e| format!("module zip file check failed: {e}"))?;
    if zip.len() as u64 > crate::zip::MAX_ZIP_FILE {
        return Err(format!(
            "module zip file check failed: module zip file is too large ({} bytes; limit is {} bytes)",
            zip.len(),
            crate::zip::MAX_ZIP_FILE
        ));
    }
    let i = crate::zip::check_zip(&mv.to_string(), &mut z).map_err(|e| match e {
        Error::Zip { reason, .. } => format!("module zip file check failed: {reason}"),
        e => format!("module zip file check failed: {e}"),
    })?;
    let mut names = Vec::with_capacity(z.len());
    for n in 0..z.len() {
        let f = z.by_index_raw(n).map_err(|e| e.to_string())?;
        names.push(f.name().map_err(|e| e.to_string())?.into_owned());
    }
    let mut mod_file = Vec::new();
    std::io::Read::read_to_end(
        &mut z.by_index(i).map_err(|e| e.to_string())?,
        &mut mod_file,
    )
    .map_err(|e| e.to_string())?;
    let name = &names[i];
    let mf = ModFile::parse(&mod_file, name).map_err(|e| e.to_string())?;
    if mf.qualified_module() != mv.path() {
        return Err(format!(
            "module path {:?} found in {name} does not match module path being published {:?}",
            mf.qualified_module(),
            mv.path()
        ));
    }
    let want = semver::major(mv.version());
    if mf.major_version() != want {
        return Err(format!(
            "major version {:?} found in {name} does not match version being published {:?}",
            mf.major_version(),
            mv.version()
        ));
    }
    for (path, dep) in &mf.deps {
        if Version::new(path, &dep.version).is_err() {
            return Err(format!("invalid dependency: {path} @ {}", dep.version));
        }
    }
    Ok(Checked { mod_file, names })
}

/// One publish: the registry operations `putCheckedModule` makes, routed to the target.
struct Put<'a> {
    reg: &'a Registry,
    loc: &'a Location,
    target: PublishTarget<'a>,
}

impl Put<'_> {
    /// `putCheckedModule`.
    fn module(
        &self,
        mv: &Version,
        zip: &[u8],
        m: &Checked,
        meta: Option<&Metadata>,
        out: &mut Published,
    ) -> std::result::Result<(), String> {
        let annotations = meta
            .map(|m| {
                if m.vcs_commit_time == 0 {
                    return Err("invalid metadata: no commit time in metadata".to_owned());
                }
                for (k, v) in [
                    ("org.cuelang.vcs-commit", &m.vcs_commit),
                    ("org.cuelang.vcs-type", &m.vcs_type),
                ] {
                    if v.is_empty() {
                        return Err(format!(
                            "invalid metadata: empty metadata value for field {k:?}"
                        ));
                    }
                }
                Ok(m)
            })
            .transpose()?;
        out.repository.clone_from(&self.loc.repository);
        // The scratch config; its error is not wrapped, as it says nothing to users.
        let config = b"{}";
        self.push_blob(&sha256_digest(config), config)?;
        let mut zip_desc = (sha256_digest(zip), zip.len());
        if let Some(tagged) = self.same_tagged_zip(mv, zip, &m.mod_file, &zip_desc.0) {
            zip_desc = tagged;
        } else {
            self.push_blob(&zip_desc.0, zip)
                .map_err(|e| format!("cannot push module contents: {e}"))?;
        }
        let mf_digest = sha256_digest(&m.mod_file);
        self.push_blob(&mf_digest, &m.mod_file)
            .map_err(|e| format!("cannot push cue.mod/module.cue contents: {e}"))?;
        // `json.Marshal(ocispec.Manifest)`: struct field order, annotations sorted by key.
        let mut manifest = format!(
            r#"{{"schemaVersion":2,"mediaType":"{MANIFEST_MEDIA_TYPE}","config":{{"mediaType":"{MODULE_ARTIFACT_TYPE}","digest":"{}","size":{}}},"layers":[{{"mediaType":"application/zip","digest":"{}","size":{}}},{{"mediaType":"{MODULE_FILE_MEDIA_TYPE}","digest":"{mf_digest}","size":{}}}]"#,
            sha256_digest(config),
            config.len(),
            zip_desc.0,
            zip_desc.1,
            m.mod_file.len()
        );
        if let Some(m) = annotations {
            let _ = write!(
                manifest,
                r#","annotations":{{"org.cuelang.vcs-commit":{},"org.cuelang.vcs-commit-time":{},"org.cuelang.vcs-type":{}}}"#,
                json_string(&m.vcs_commit),
                // `time.Unix(t, 0)` is in the local zone, which `json.Marshal` keeps.
                json_string(&crate::localtime::format_rfc3339(m.vcs_commit_time)),
                json_string(&m.vcs_type)
            );
        }
        manifest.push('}');
        self.push_manifest(mv, manifest.as_bytes(), out)
    }

    /// `pushBlob`: skips blobs the registry already has (`ResolveBlob`), which only a real
    /// registry is asked about.
    fn push_blob(&self, digest: &str, data: &[u8]) -> std::result::Result<(), String> {
        match self.target {
            PublishTarget::Registry => {
                if self
                    .reg
                    .client()
                    .resolve_blob(self.loc, digest)
                    .is_ok_and(|s| s.is_some())
                {
                    return Ok(());
                }
                self.reg.client().push_blob(self.loc, digest, data)
            }
            PublishTarget::DryRun => Ok(()),
            PublishTarget::ImageLayout(dir) => write_blob(dir, digest, data),
        }
    }

    fn push_manifest(
        &self,
        mv: &Version,
        data: &[u8],
        out: &mut Published,
    ) -> std::result::Result<(), String> {
        let digest = sha256_digest(data);
        out.tag.clone_from(&self.loc.tag);
        out.digest.clone_from(&digest);
        out.index
            .push((self.loc.tag.clone(), digest.clone(), data.len()));
        match self.target {
            PublishTarget::Registry => self
                .reg
                .client()
                .push_manifest(self.loc, &self.loc.tag, data, MANIFEST_MEDIA_TYPE)
                .map_err(|e| format!("cannot tag {mv}: {e}")),
            PublishTarget::DryRun => Ok(()),
            PublishTarget::ImageLayout(dir) => write_blob(dir, &digest, data),
        }
    }

    /// `sameTaggedZip`: the tagged module's zip descriptor when the tag already holds the same
    /// files (perhaps zipped differently). Any failure counts as a mismatch.
    fn same_tagged_zip(
        &self,
        mv: &Version,
        zip: &[u8],
        mod_file: &[u8],
        digest: &str,
    ) -> Option<(String, usize)> {
        if !matches!(self.target, PublishTarget::Registry) {
            // The dry-run targets cannot read the registry.
            return None;
        }
        let (tagged_zip, tagged_mod) = self.reg.module_descriptors(mv).ok()?;
        if tagged_zip.digest == digest {
            return Some((tagged_zip.digest, zip.len()));
        }
        if tagged_zip.size > crate::zip::MAX_ZIP_FILE
            || tagged_mod.digest != sha256_digest(mod_file)
        {
            return None;
        }
        let mut data = Vec::new();
        self.reg.write_zip(mv, &mut data).ok()?;
        if zip_hash(&data)? != zip_hash(zip)? {
            return None;
        }
        Some((tagged_zip.digest, usize::try_from(tagged_zip.size).ok()?))
    }
}

/// `dirhash.Hash1` over a zip's entries.
fn zip_hash(zip: &[u8]) -> Option<String> {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};
    let mut z = ::zip::ZipArchive::new(Cursor::new(zip)).ok()?;
    let mut files = Vec::new();
    for i in 0..z.len() {
        let mut f = z.by_index(i).ok()?;
        let name = f.name().ok()?.into_owned();
        if name.contains('\n') {
            return None;
        }
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut data).ok()?;
        files.push((name, crate::oci::hex(&Sha256::digest(&data))));
    }
    files.sort();
    let mut summary = String::new();
    for (name, h) in files {
        let _ = writeln!(summary, "{h}  {name}");
    }
    Some(format!(
        "h1:{}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(summary.as_bytes()))
    ))
}

/// Writes a blob of an OCI image layout, creating the layout on first use.
fn write_blob(dir: &Path, digest: &str, data: &[u8]) -> std::result::Result<(), String> {
    if !dir.join("oci-layout").exists() {
        std::fs::create_dir(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        std::fs::write(
            dir.join("oci-layout"),
            "{\n    \"imageLayoutVersion\": \"1.0.0\"\n}\n",
        )
        .map_err(|e| e.to_string())?;
    }
    let (alg, hex) = digest.split_once(':').unwrap_or(("sha256", digest));
    let p = dir.join("blobs").join(alg).join(hex);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&p, data)
        .map_err(|e| format!("cannot copy blob to {:?}: {e}", p.display().to_string()))
}

/// `writeIndex`: `index.json` listing the manifests, as `json.MarshalIndent(_, "", "\t")`.
fn write_index(dir: &Path, manifests: &[(String, String, usize)]) -> Result<()> {
    let mut s = String::from(
        "{\n\t\"schemaVersion\": 2,\n\t\"mediaType\": \"application/vnd.oci.image.index.v1+json\",\n\t\"manifests\": ",
    );
    if manifests.is_empty() {
        s.push_str("null");
    } else {
        s.push_str("[\n");
        for (i, (tag, digest, size)) in manifests.iter().enumerate() {
            let _ = write!(
                s,
                "\t\t{{\n\t\t\t\"mediaType\": \"{MANIFEST_MEDIA_TYPE}\",\n\t\t\t\"digest\": \"{digest}\",\n\t\t\t\"size\": {size},\n\t\t\t\"annotations\": {{\n\t\t\t\t\"org.opencontainers.image.ref.name\": {}\n\t\t\t}}\n\t\t}}",
                json_string(tag)
            );
            s.push_str(if i + 1 < manifests.len() { ",\n" } else { "\n" });
        }
        s.push_str("\t]");
    }
    s.push_str("\n}\n");
    let p = dir.join("index.json");
    std::fs::write(&p, s).map_err(|e| Error::io(p, e))
}

/// A JSON string as Go's `encoding/json` writes it (HTML characters escaped).
pub(crate) fn json_string(s: &str) -> String {
    json_escape(s, true)
}

/// `encoding/json` string escaping, with or without its HTML escapes (`<`, `>`, `&`).
pub(crate) fn json_escape(s: &str, html: bool) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '<' | '>' | '&' if html => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            '\u{2028}' | '\u{2029}' => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}
