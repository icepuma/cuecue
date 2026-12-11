//! Copying a module between registries (Go's `modregistry.Client.Mirror`), with the dry run of
//! `cue mod mirror` (its `modMirrorRegistryShim`), which reports writes instead of making them.

use crate::config::Location;
use crate::error::{Error, Result};
use crate::module::Version;
use crate::registry::{Descriptor, Registry};
use serde_json::Value;

const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// Where `Registry::mirror` sends its writes.
pub enum MirrorWrites<'a> {
    /// Push to the destination registry.
    Push,
    /// Report each push (`push <ref> [<n> bytes]`) and tag (`tag <ref>`) instead.
    DryRun(&'a mut dyn FnMut(String)),
}

impl std::fmt::Debug for MirrorWrites<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MirrorWrites::Push => "Push",
            MirrorWrites::DryRun(_) => "DryRun",
        })
    }
}

impl Registry {
    /// Ensures `mv` and everything its manifest refers to is in `dst`, identical to here.
    /// Errors read as Go's.
    pub fn mirror(
        &self,
        dst: &Registry,
        mv: &Version,
        writes: &mut MirrorWrites<'_>,
    ) -> Result<()> {
        let m = self.manifest(mv)?;
        let fail = |e: String| Error::Publish(e);
        let dst_loc = dst
            .resolver()
            .resolve(mv.base_path(), mv.version())
            .ok_or_else(|| {
                fail(format!(
                    "cannot resolve module in destination: cannot resolve {} (version {:?}) to registry: no registry configured for module",
                    mv.base_path(),
                    mv.version()
                ))
            })?;
        let name = mv.to_string();
        for d in &m.refs {
            self.mirror_blob(dst, &m.loc, &dst_loc, &name, d, writes)
                .map_err(fail)?;
        }
        if !dst
            .client()
            .has_manifest(&dst_loc, &m.digest)
            .unwrap_or(false)
        {
            push_manifest(
                dst,
                &dst_loc,
                &dst_loc.tag,
                &m.contents,
                MANIFEST_MEDIA_TYPE,
                writes,
            )
            .map_err(|e| fail(format!("cannot tag {mv}: {e}")))?;
        }
        self.mirror_referrers(dst, &m.loc, &dst_loc, &name, &m.digest, writes)
            .map_err(fail)
    }

    /// `mirrorBlob`.
    fn mirror_blob(
        &self,
        dst: &Registry,
        src_loc: &Location,
        dst_loc: &Location,
        module: &str,
        d: &Descriptor,
        writes: &mut MirrorWrites<'_>,
    ) -> std::result::Result<(), String> {
        if let Ok(Some(size)) = dst.client().resolve_blob(dst_loc, &d.digest) {
            if size != d.size {
                return Err(format!(
                    "destination size ({size}) does not agree with source size ({}) in blob {}",
                    d.size, d.digest
                ));
            }
            return Ok(());
        }
        let mut data = Vec::new();
        self.client()
            .get_blob(src_loc, module, &d.digest, d.size, &mut data)
            .map_err(|e| e.to_string())?;
        match writes {
            MirrorWrites::Push => dst.client().push_blob(dst_loc, &d.digest, &data),
            MirrorWrites::DryRun(report) => {
                report(format!(
                    "push {}/{}@{} [{} bytes]",
                    dst_loc.host, dst_loc.repository, d.digest, d.size
                ));
                Ok(())
            }
        }
    }

    /// `mirrorReferrers`: the manifests whose subject is `digest`, with their blobs.
    fn mirror_referrers(
        &self,
        dst: &Registry,
        src_loc: &Location,
        dst_loc: &Location,
        module: &str,
        digest: &str,
        writes: &mut MirrorWrites<'_>,
    ) -> std::result::Result<(), String> {
        let referrers = self
            .client()
            .referrers(src_loc, module, digest)
            .map_err(|e| format!("failed to get referrers: {e}"))?;
        for r in referrers {
            let rd = r.get("digest").and_then(Value::as_str).unwrap_or("");
            if dst.client().has_manifest(dst_loc, rd).unwrap_or(false) {
                continue;
            }
            let at = Location {
                tag: rd.to_owned(),
                ..src_loc.clone()
            };
            let m = self
                .client()
                .get_manifest(&at, module)
                .map_err(|e| e.to_string())
                .and_then(|m| m.ok_or_else(|| "manifest unknown to registry".to_owned()))
                .map_err(|e| format!("failed to get referrer manifest {rd}: {e}"))?;
            let v: Value = serde_json::from_slice(&m.bytes).map_err(|e| {
                format!(
                    "failed to parse referrer manifest {rd}: cannot decode {} content as manifest: {e}",
                    m.media_type
                )
            })?;
            for l in v.get("config").into_iter().chain(
                v.get("layers")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice),
            ) {
                let d = Descriptor {
                    digest: l
                        .get("digest")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    size: l.get("size").and_then(Value::as_u64).unwrap_or(0),
                };
                self.mirror_blob(dst, src_loc, dst_loc, module, &d, writes)
                    .map_err(|e| format!("failed to mirror blobs for referrer {rd}: {e}"))?;
            }
            push_manifest(dst, dst_loc, "", &m.bytes, &m.media_type, writes)
                .map_err(|e| format!("failed to push referrer manifest {rd}: {e}"))?;
        }
        Ok(())
    }
}

/// `PushManifest` under `tag`, or by digest when `tag` is empty.
fn push_manifest(
    dst: &Registry,
    loc: &Location,
    tag: &str,
    data: &[u8],
    media_type: &str,
    writes: &mut MirrorWrites<'_>,
) -> std::result::Result<(), String> {
    let digest = crate::oci::sha256_digest(data);
    match writes {
        MirrorWrites::Push => {
            let reference = if tag.is_empty() { digest.as_str() } else { tag };
            dst.client().push_manifest(loc, reference, data, media_type)
        }
        MirrorWrites::DryRun(report) => {
            let tag = if tag.is_empty() {
                String::new()
            } else {
                format!(":{tag}")
            };
            report(format!("tag {}/{}{tag}@{digest}", loc.host, loc.repository));
            Ok(())
        }
    }
}
