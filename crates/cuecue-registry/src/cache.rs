//! The on-disk module cache, laid out exactly like Go `cue`'s (`mod/modcache`) so both tools
//! share one cache:
//!
//! ```text
//! $CUE_CACHE_DIR/mod/download/<escaped path>/@v/<version>.mod      module.cue of that version
//! $CUE_CACHE_DIR/mod/download/<escaped path>/@v/<version>.zip      module zip
//! $CUE_CACHE_DIR/mod/download/<escaped path>/@v/<version>.lock     flock guarding download/extract
//! $CUE_CACHE_DIR/mod/download/<escaped path>/@v/<version>.partial  present while extracting
//! $CUE_CACHE_DIR/mod/extract/<escaped path>@<version>/              extracted, read-only tree
//! ```
//!
//! Locks are `flock`/`LockFileEx` via `std::fs::File::lock`, the same primitive Go's
//! `lockedfile` uses, so concurrent `cue` and cuecue processes exclude each other.

use crate::config::Env;
use crate::error::{Error, Result};
use crate::modfile::ModFile;
use crate::module::{self, Version, split_path_version};
use crate::registry::Registry;
use crate::semver;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// A module cache backed by a registry, or offline (cache only).
#[derive(Debug)]
pub struct ModuleCache {
    /// `<cache dir>/mod`.
    dir: PathBuf,
    /// Why there is no cache directory, for a lazily configured cache: reported when the
    /// cache is first needed, as Go's `getLazyRegistry` does.
    dir_err: Option<String>,
    registry: Option<Registry>,
    /// Why there is no registry, for a lazily configured cache whose configuration is invalid.
    config_err: Option<String>,
    mod_files: Mutex<HashMap<Version, Arc<ModFile>>>,
}

impl ModuleCache {
    /// A cache in `cache_dir` (the equivalent of `$CUE_CACHE_DIR`) that downloads from
    /// `registry` when needed.
    pub fn new(cache_dir: impl Into<PathBuf>, registry: Registry) -> Self {
        Self::build(&cache_dir.into(), Some(registry))
    }

    /// A cache that never touches the network: anything not cached is an [`Error::Offline`].
    pub fn offline(cache_dir: impl Into<PathBuf>) -> Self {
        Self::build(&cache_dir.into(), None)
    }

    /// Configures from the process environment (`$CUE_CACHE_DIR`, `$CUE_REGISTRY`, ...).
    pub fn from_env() -> Result<Self> {
        Self::with_env(Env::process(), false)
    }

    /// Configures from `env`; `offline` disables the registry.
    pub fn with_env(env: Env, offline: bool) -> Result<Self> {
        let dir = env.cache_dir()?;
        Ok(if offline {
            Self::offline(dir)
        } else {
            Self::new(dir, Registry::with_env(env)?)
        })
    }

    /// Like [`Self::from_env`], but an unknown cache directory or an invalid registry
    /// configuration is only reported when the cache or the registry is needed (Go's
    /// `getLazyRegistry`).
    pub fn lazy_from_env() -> Result<Self> {
        let env = Env::process();
        let (dir, dir_err) = match env.cache_dir() {
            Ok(d) => (d, None),
            Err(e) => (PathBuf::new(), Some(e.to_string())),
        };
        let cache = match Registry::with_env(env) {
            Ok(r) => Self::new(dir, r),
            Err(e) => ModuleCache {
                config_err: Some(e.to_string()),
                ..Self::offline(dir)
            },
        };
        Ok(ModuleCache { dir_err, ..cache })
    }

    fn build(cache_dir: &Path, registry: Option<Registry>) -> Self {
        ModuleCache {
            dir: cache_dir.join("mod"),
            dir_err: None,
            registry,
            config_err: None,
            mod_files: Mutex::default(),
        }
    }

    /// The `mod` directory holding `download/` and `extract/`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The registry, unless offline.
    pub fn registry(&self) -> Option<&Registry> {
        self.registry.as_ref()
    }

    fn online(&self, mv: &Version) -> Result<&Registry> {
        self.registry
            .as_ref()
            .ok_or_else(|| match &self.config_err {
                Some(e) => Error::Config(e.clone()),
                None => Error::Offline {
                    module: mv.to_string(),
                },
            })
    }

    /// The `mod` directory, or why it is unknown.
    fn mod_dir(&self) -> Result<&Path> {
        match &self.dir_err {
            Some(e) => Err(Error::Config(e.clone())),
            None => Ok(&self.dir),
        }
    }

    fn cache_path(&self, mv: &Version, suffix: &str) -> Result<PathBuf> {
        if mv.version().is_empty() {
            return Err(Error::InvalidVersion {
                version: String::new(),
                reason: format!("non-semver module version {mv}"),
            });
        }
        let esc = module::escape_path(mv.base_path())?;
        let ver = module::escape_version(mv.version())?;
        Ok(self
            .mod_dir()?
            .join("download")
            .join(esc)
            .join("@v")
            .join(format!("{ver}.{suffix}")))
    }

    fn extract_dir(&self, mv: &Version) -> Result<PathBuf> {
        let esc = module::escape_path(mv.base_path())?;
        let ver = module::escape_version(mv.version())?;
        Ok(self.mod_dir()?.join("extract").join(format!("{esc}@{ver}")))
    }

    /// Whether the extracted directory is complete.
    fn extracted(&self, mv: &Version) -> Result<(PathBuf, bool)> {
        let dir = self.extract_dir(mv)?;
        let complete = dir.is_dir() && !self.cache_path(mv, "partial")?.exists();
        Ok((dir, complete))
    }

    fn lock(&self, mv: &Version) -> Result<File> {
        let path = self.cache_path(mv, "lock")?;
        let parent = path.parent().unwrap_or(&self.dir);
        fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        let f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| Error::io(&path, e))?;
        f.lock().map_err(|e| Error::io(&path, e))?;
        Ok(f)
    }

    /// The extracted directory of a module version, if it is fully in the cache.
    pub fn fetch_from_cache(&self, mv: &Version) -> Result<Option<PathBuf>> {
        let (dir, complete) = self.extracted(mv)?;
        Ok(complete.then_some(dir))
    }

    /// The extracted directory of a module version, downloading and extracting it if needed.
    pub fn fetch(&self, mv: &Version) -> Result<PathBuf> {
        if let Some(dir) = self.fetch_from_cache(mv)? {
            return Ok(dir);
        }
        let reg = self.online(mv)?;
        let zip = self.download_zip(reg, mv)?;
        let _lock = self.lock(mv)?;
        let (dir, complete) = self.extracted(mv)?;
        if complete {
            return Ok(dir);
        }
        if dir.exists() {
            remove_all(&dir)?;
        }
        let partial = self.cache_path(mv, "partial")?;
        if let Some(p) = dir.parent() {
            fs::create_dir_all(p).map_err(|e| Error::io(p, e))?;
        }
        File::create(&partial).map_err(|e| Error::io(&partial, e))?;
        if let Err(e) = crate::zip::unzip(&dir, &mv.to_string(), &zip) {
            if remove_all(&dir).is_ok() {
                let _ = fs::remove_file(&partial);
            }
            return Err(e);
        }
        fs::remove_file(&partial).map_err(|e| Error::io(&partial, e))?;
        make_dirs_read_only(&dir);
        Ok(dir)
    }

    fn download_zip(&self, reg: &Registry, mv: &Version) -> Result<PathBuf> {
        let zip = self.cache_path(mv, "zip")?;
        if zip.exists() {
            return Ok(zip);
        }
        let _lock = self.lock(mv)?;
        if zip.exists() {
            return Ok(zip);
        }
        let dir = zip.parent().unwrap_or(&self.dir);
        let base = zip
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        // Leftovers of interrupted downloads; safe to remove under the lock.
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with(&base) && n.ends_with(".tmp") {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        write_atomic(&zip, |f| reg.write_zip(mv, f))?;
        Ok(zip)
    }

    /// The parsed module file of a module version, from the cache or the registry. Memoised.
    pub fn mod_file(&self, mv: &Version) -> Result<Arc<ModFile>> {
        if let Some(m) = self
            .mod_files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(mv)
        {
            return Ok(m.clone());
        }
        let data = self.mod_file_data(mv)?;
        let mf = ModFile::parse(&data, "cue.mod/module.cue").map_err(|e| Error::Module {
            module: mv.to_string(),
            reason: e.to_string(),
        })?;
        let mf = Arc::new(mf);
        self.mod_files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(mv.clone(), mf.clone());
        Ok(mf)
    }

    fn mod_file_data(&self, mv: &Version) -> Result<Vec<u8>> {
        let path = self.cache_path(mv, "mod")?;
        if let Ok(d) = fs::read(&path) {
            return Ok(d);
        }
        let reg = self.online(mv)?;
        let _lock = self.lock(mv)?;
        if let Ok(d) = fs::read(&path) {
            return Ok(d);
        }
        let data = reg.module_file(mv)?;
        write_atomic(&path, |f| {
            f.write_all(&data).map_err(|e| Error::io(&path, e))
        })?;
        Ok(data)
    }

    /// The versions of a module, sorted. Online this asks the registry; offline it lists the
    /// versions whose module file is cached. `mpath` may carry a major version.
    pub fn module_versions(&self, mpath: &str) -> Result<Vec<String>> {
        if let Some(r) = &self.registry {
            return r.module_versions(mpath);
        }
        let (base, major, has_major) = split_path_version(mpath);
        let Ok(esc) = module::escape_path(base) else {
            return Ok(Vec::new());
        };
        let Ok(entries) = fs::read_dir(self.mod_dir()?.join("download").join(esc).join("@v"))
        else {
            return Ok(Vec::new());
        };
        let mut out: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.strip_suffix(".mod").map(unescape))
            .filter(|v| semver::is_valid(v) && (!has_major || semver::major(v) == major))
            .collect();
        semver::sort(&mut out);
        Ok(out)
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut bang = false;
    for c in s.chars() {
        match (bang, c) {
            (false, '!') => bang = true,
            (true, c) => {
                out.push(c.to_ascii_uppercase());
                bang = false;
            }
            (false, c) => out.push(c),
        }
    }
    out
}

/// Writes `path` via a uniquely named temporary file in the same directory plus a rename, so
/// readers never see partial content.
fn write_atomic(path: &Path, fill: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let nonce = u64::from(std::process::id()) << 20
        ^ N.fetch_add(1, Ordering::Relaxed)
        ^ u64::from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos()),
        );
    let tmp = dir.join(format!("{name}{}.tmp", nonce % 1_000_000_000));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| Error::io(&tmp, e))?;
    let res = fill(&mut f);
    drop(f);
    match res.and_then(|()| fs::rename(&tmp, path).map_err(|e| Error::io(path, e))) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Best-effort removal of write permission from `dir` and its subdirectories.
fn make_dirs_read_only(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut dirs = Vec::new();
        walk_dirs(dir, &mut dirs);
        for d in dirs.iter().rev() {
            if let Ok(m) = fs::metadata(d) {
                let mode = m.permissions().mode();
                if mode & 0o222 != 0 {
                    let _ = fs::set_permissions(d, fs::Permissions::from_mode(mode & !0o222));
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Removes a cache directory, first making its directories writable again.
pub(crate) fn remove_all(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o777));
        let mut dirs = Vec::new();
        walk_dirs(dir, &mut dirs);
        for d in &dirs {
            let _ = fs::set_permissions(d, fs::Permissions::from_mode(0o777));
        }
    }
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::io(dir, e)),
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn walk_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    out.push(dir.to_owned());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    subs.sort();
    for s in subs {
        walk_dirs(&s, out);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn parsed_versions_still_require_valid_cache_paths() {
        let cache = ModuleCache::offline("/c");
        for name in ["foo@v1.0.0", "example.com/../foo@v1.0.0"] {
            let mv = Version::parse(name).unwrap();
            assert!(matches!(
                cache.cache_path(&mv, "mod"),
                Err(Error::InvalidPath { .. })
            ));
            assert!(matches!(
                cache.extract_dir(&mv),
                Err(Error::InvalidPath { .. })
            ));
        }
    }

    #[test]
    fn layout() {
        let c = ModuleCache::offline("/c");
        let mv = Version::new("github.com/foo/bar", "v1.0.0-RC").unwrap();
        assert_eq!(
            c.cache_path(&mv, "mod").unwrap(),
            PathBuf::from("/c/mod/download/github.com/foo/bar/@v/v1.0.0-!r!c.mod")
        );
        assert_eq!(
            c.extract_dir(&mv).unwrap(),
            PathBuf::from("/c/mod/extract/github.com/foo/bar@v1.0.0-!r!c")
        );
        assert_eq!(unescape("v1.0.0-!r!c"), "v1.0.0-RC");
        assert!(matches!(c.fetch(&mv), Err(Error::Offline { .. })));
        assert_eq!(
            c.module_versions("github.com/foo/bar").unwrap(),
            [] as [std::string::String; 0]
        );
    }
}
