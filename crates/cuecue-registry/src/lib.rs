//! CUE module registry support: `$CUE_REGISTRY` routing, an OCI distribution client with
//! registry auth, a module cache shared byte-for-byte with Go `cue`, minimal version selection,
//! and `mod tidy`/`mod get` as library functions. This is the only cuecue crate that does
//! network I/O.
//!
//! ```no_run
//! use cuecue_registry::{ModFile, ModuleCache};
//!
//! let cache = ModuleCache::from_env()?; // $CUE_CACHE_DIR, $CUE_REGISTRY, credentials
//! let mf = ModFile::parse_non_strict(&std::fs::read("cue.mod/module.cue").unwrap(), "cue.mod/module.cue")?;
//! let resolved = cache.resolve(&mf)?; // minimal version selection
//! for m in &resolved.modules {
//!     let dir = cache.fetch(m)?; // extracted, read-only module tree
//!     println!("{m} at {}", dir.display());
//! }
//! # Ok::<(), cuecue_registry::Error>(())
//! ```
//!
//! # Plugging into `cuecue-load`
//!
//! The loader's module resolver needs one operation: given an import path, the module that
//! provides it and the package directory. [`ResolvedModules::locate_package`] is exactly that
//! (it fetches as needed), so an adapter is
//!
//! ```ignore
//! impl cuecue_load::ModuleResolver for RegistryResolver {
//!     fn resolve(&self, import_path: &str) -> Result<Option<PathBuf>, _> {
//!         Ok(self.resolved.locate_package(&self.cache, import_path)?.map(|(_, dir)| dir))
//!     }
//! }
//! ```
//!
//! with the module tree read through the loader's ordinary `FileSystem` (the cache is a plain
//! directory). Hosts that must not touch the network use [`ModuleCache::offline`].
//!
//! # Dependencies
//!
//! HTTP is `ureq` 3 (blocking, no async runtime) over `rustls` with the `ring` provider and
//! webpki roots; zips are read with `zip` (deflate via `flate2`'s pure-Rust backend) and written
//! with a port of Go's `archive/zip` and `compress/flate`, byte for byte; digests with `sha2`; JSON with `serde_json`.

// `.cue`, `.tmp` and `_tool.cue` suffixes are case-sensitive in Go `cue` too.
#![allow(clippy::case_sensitive_file_extension_comparisons)]

mod auth;
mod cache;
mod config;
mod error;
mod flate;
mod httplog;
use cuecue_stdlib::time::local as localtime;
mod login;
mod mirror;
mod modfile;
mod module;
mod mvs;
mod oci;
mod publish;
mod registry;
mod replace;
pub mod semver;
pub mod server;
mod tidy;
mod zip;
mod zipw;

pub use cache::ModuleCache;
pub use config::{DEFAULT_REGISTRY, Env, Location, Resolver};
pub use error::{Error, Result};
pub use login::{DeviceAuth, OAuth, OAuthError, Token, store_login};
pub use mirror::MirrorWrites;
pub use modfile::{Dep, LANGUAGE_VERSION, Lit, ModFile};
pub use module::{
    ImportPath, Version, check_file_path, check_import_path, check_path,
    check_path_without_version, escape_path, escape_version, is_stdlib_package, split_path_version,
};
pub use mvs::{Imports, Located, ResolvedModules};
pub use oci::status_text;
pub use publish::{Metadata, PublishTarget, Published};
pub use registry::{Registry, latest_version};
pub use replace::{MainModule, check_replacement};
pub use tidy::{Tidied, check_tidy, get, resolve_absolute_package, tidy};
pub use zip::{MAX_CUE_MOD, MAX_LICENSE, MAX_ZIP_FILE, ZipFile, create_zip, create_zip_from_dir};
pub use zipw::ZipWriter;
