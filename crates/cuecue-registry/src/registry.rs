//! The module registry client (Go's `mod/modregistry` read side plus `modconfig.Resolver`).

use crate::config::{Env, Location, Resolver};
use crate::error::{Error, Result};
use crate::module::{self, Version, split_path_version};
use crate::oci::Client;
use crate::semver;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};

const MODULE_ARTIFACT_TYPE: &str = "application/vnd.cue.module.v1+json";
const MODULE_FILE_MEDIA_TYPE: &str = "application/vnd.cue.modulefile.v1";

/// A blob reference from a manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Descriptor {
    pub digest: String,
    pub size: u64,
}

/// A module's manifest, validated to be a CUE module.
#[derive(Clone, Debug)]
pub(crate) struct ModuleManifest {
    pub loc: Location,
    zip: Descriptor,
    mod_file: Descriptor,
    /// The manifest as served, and its digest.
    pub contents: Vec<u8>,
    pub digest: String,
    /// Everything the manifest refers to: config, layers, subject (`manifestRefs`).
    pub refs: Vec<Descriptor>,
}

/// Fetches modules from OCI registries, routed by `$CUE_REGISTRY`.
#[derive(Debug)]
pub struct Registry {
    resolver: Resolver,
    client: Client,
    manifests: Mutex<HashMap<Version, Arc<ModuleManifest>>>,
}

impl Registry {
    /// Configures from the process environment (`$CUE_REGISTRY`, docker and `cue login`
    /// credentials).
    pub fn from_env() -> Result<Self> {
        Self::with_env(Env::process())
    }

    /// Configures from the given environment.
    pub fn with_env(env: Env) -> Result<Self> {
        let resolver = Resolver::from_cue_registry(&env.get("CUE_REGISTRY").unwrap_or_default())?;
        Ok(Self::new(resolver, env))
    }

    /// A registry with an explicit resolver; `env` is used for credentials.
    pub fn new(resolver: Resolver, env: Env) -> Self {
        Registry {
            resolver,
            client: Client::new(env),
            manifests: Mutex::default(),
        }
    }

    /// The module-path → location routing.
    pub fn resolver(&self) -> &Resolver {
        &self.resolver
    }

    /// All published versions of a module, sorted. `mpath` may carry a major version
    /// (`foo.com/bar@v1`) to restrict the result. Unknown modules have no versions.
    pub fn module_versions(&self, mpath: &str) -> Result<Vec<String>> {
        let (base, major, has_major) = split_path_version(mpath);
        let Some(loc) = self.resolver.resolve(base, "") else {
            return Ok(Vec::new());
        };
        if !module::is_oci_repository(&loc.repository) {
            return Ok(Vec::new());
        }
        let tags = self.client.list_tags(&loc, mpath)?.unwrap_or_default();
        let mut versions: Vec<String> = tags
            .into_iter()
            .filter_map(|t| t.strip_prefix(loc.tag.as_str()).map(String::from))
            .filter(|v| semver::is_valid(v) && (!has_major || semver::major(v) == major))
            .collect();
        semver::sort(&mut versions);
        Ok(versions)
    }

    /// Fetches the `cue.mod/module.cue` contents of a module version.
    pub fn module_file(&self, mv: &Version) -> Result<Vec<u8>> {
        let m = self.manifest(mv)?;
        let mut out = Vec::new();
        self.client.get_blob(
            &m.loc,
            &mv.to_string(),
            &m.mod_file.digest,
            m.mod_file.size,
            &mut out,
        )?;
        Ok(out)
    }

    /// Streams the module zip of a module version into `w`, verifying its digest.
    pub fn write_zip(&self, mv: &Version, w: &mut dyn Write) -> Result<()> {
        let m = self.manifest(mv)?;
        if m.zip.size > crate::zip::MAX_ZIP_FILE {
            return Err(Error::Zip {
                module: mv.to_string(),
                reason: format!(
                    "module zip file is too large ({} bytes; limit is {} bytes)",
                    m.zip.size,
                    crate::zip::MAX_ZIP_FILE
                ),
            });
        }
        self.client
            .get_blob(&m.loc, &mv.to_string(), &m.zip.digest, m.zip.size, w)
    }

    /// The HTTP client, for publishing.
    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    /// The zip and module file descriptors of a published module version (`GetModule`).
    pub(crate) fn module_descriptors(&self, mv: &Version) -> Result<(Descriptor, Descriptor)> {
        let m = self.manifest(mv)?;
        Ok((m.zip.clone(), m.mod_file.clone()))
    }

    /// `GetModule`: fetches and validates the manifest, memoised per process.
    pub(crate) fn manifest(&self, mv: &Version) -> Result<Arc<ModuleManifest>> {
        if let Some(m) = self
            .manifests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(mv)
        {
            return Ok(m.clone());
        }
        let name = mv.to_string();
        // Go's `GetModule` names no registry for a missing module.
        let not_found = || Error::NotFound {
            module: name.clone(),
            host: None,
        };
        let loc = self
            .resolver
            .resolve(mv.base_path(), mv.version())
            .ok_or_else(not_found)?;
        let m = self
            .client
            .get_manifest(&loc, &name)?
            .ok_or_else(not_found)?;
        let bad = |reason: String| Error::Registry {
            module: name.clone(),
            host: loc.host.clone(),
            status: 200,
            message: reason,
        };
        if !(m.media_type.ends_with("+json") || m.media_type.ends_with("/json")) {
            return Err(bad(format!(
                "expected JSON media type but {:?} does not look like JSON",
                m.media_type
            )));
        }
        let v: Value = serde_json::from_slice(&m.bytes).map_err(|e| {
            bad(format!(
                "cannot decode {} content as manifest: {e}",
                m.media_type
            ))
        })?;
        if v.pointer("/config/mediaType").and_then(Value::as_str) != Some(MODULE_ARTIFACT_TYPE) {
            return Err(bad(format!(
                "{name} does not resolve to a manifest (media type is {:?})",
                m.media_type
            )));
        }
        let layers = v
            .get("layers")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        if layers.len() != 2 {
            return Err(bad(format!(
                "module manifest should refer to exactly two blobs, but got {}",
                layers.len()
            )));
        }
        let str_of = |l: &Value, k: &str| l.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        if str_of(&layers[1], "mediaType") != MODULE_FILE_MEDIA_TYPE
            && str_of(&layers[1], "artifactType") != MODULE_FILE_MEDIA_TYPE
        {
            return Err(bad(format!(
                "unexpected media type {:?} for module file blob",
                str_of(&layers[1], "mediaType")
            )));
        }
        let desc = |l: &Value| -> Result<Descriptor> {
            let size = l
                .get("size")
                .and_then(Value::as_u64)
                .ok_or_else(|| bad("layer without size".into()))?;
            Ok(Descriptor {
                digest: str_of(l, "digest"),
                size,
            })
        };
        let mut refs = Vec::new();
        for l in v
            .get("config")
            .into_iter()
            .chain(layers)
            .chain(v.get("subject"))
        {
            refs.push(desc(l)?);
        }
        let mm = Arc::new(ModuleManifest {
            zip: desc(&layers[0])?,
            mod_file: desc(&layers[1])?,
            loc,
            digest: crate::oci::sha256_digest(&m.bytes),
            contents: m.bytes,
            refs,
        });
        self.manifests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(mv.clone(), mm.clone());
        Ok(mm)
    }
}

/// `LatestVersion`: the highest release, else the highest prerelease, else `None`.
pub fn latest_version(versions: &[String]) -> Option<&str> {
    let max = |stable: bool| {
        versions
            .iter()
            .filter(|v| !stable || semver::prerelease(v).is_empty())
            .max_by(|a, b| semver::compare(a, b))
            .map(String::as_str)
    };
    max(true).or_else(|| max(false))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn latest() {
        let v = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            latest_version(&v(&["v0.1.0", "v0.3.0-rc.1", "v0.2.0"])),
            Some("v0.2.0")
        );
        assert_eq!(
            latest_version(&v(&["v0.3.0-rc.1", "v0.3.0-rc.2"])),
            Some("v0.3.0-rc.2")
        );
        assert_eq!(latest_version(&[]), None);
    }
}
