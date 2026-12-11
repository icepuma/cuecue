//! Locating packages of dependency modules (registry modules) for imports.

use std::sync::Arc;

use crate::fs::FileSystem;

/// A package found in a dependency module.
#[derive(Clone)]
#[non_exhaustive]
pub struct ResolvedPackage {
    /// The module, `path@version` (e.g. `example.com/foo@v0.1.0`).
    pub module: String,
    /// The filesystem holding the module tree.
    pub fs: Arc<dyn FileSystem + Send + Sync>,
    /// The module root in `fs` (holding `cue.mod/module.cue`).
    pub module_root: String,
    /// The package directory in `fs`.
    pub dir: String,
    /// How paths in `fs` are shown (an OS path prefix such as the module cache directory).
    pub display_root: String,
}

impl ResolvedPackage {
    pub fn new(
        module: impl Into<String>,
        fs: Arc<dyn FileSystem + Send + Sync>,
        module_root: impl Into<String>,
        dir: impl Into<String>,
    ) -> ResolvedPackage {
        ResolvedPackage {
            module: module.into(),
            fs,
            module_root: module_root.into(),
            dir: dir.into(),
            display_root: String::new(),
        }
    }

    #[must_use]
    pub fn with_display_root(mut self, root: impl Into<String>) -> Self {
        self.display_root = root.into();
        self
    }
}

impl std::fmt::Debug for ResolvedPackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedPackage")
            .field("module", &self.module)
            .field("module_root", &self.module_root)
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// Finds packages of dependency modules (`deps` in `cue.mod/module.cue`). Packages of the main
/// module and of `cue.mod/{gen,pkg,usr}` are found by the loader itself.
pub trait ModuleResolver {
    /// The package for an import path (`foo.com/bar`, `foo.com/bar@v1:baz`), or `Ok(None)` if
    /// no dependency provides it. Errors are messages like `cue`'s (`ambiguous import: ...`).
    fn resolve(&self, import_path: &str) -> Result<Option<ResolvedPackage>, String>;
}

#[cfg(feature = "registry")]
mod registry {
    use std::path::Path;
    use std::sync::Arc;

    use cuecue_registry::{ModFile, ModuleCache, ResolvedModules};

    use super::{ModuleResolver, ResolvedPackage};
    use crate::fs::OsFs;

    /// A [`ModuleResolver`] over the CUE module cache and registry, via `cuecue-registry`.
    #[derive(Debug)]
    pub struct RegistryResolver {
        cache: ModuleCache,
        resolved: ResolvedModules,
    }

    impl RegistryResolver {
        pub fn new(cache: ModuleCache, resolved: ResolvedModules) -> RegistryResolver {
            RegistryResolver { cache, resolved }
        }

        /// Runs minimal version selection for a main module file (the bytes of
        /// `cue.mod/module.cue`), fetching module files as needed.
        pub fn for_module(
            cache: ModuleCache,
            module_cue: &[u8],
        ) -> Result<RegistryResolver, cuecue_registry::Error> {
            let mf = ModFile::parse_non_strict(module_cue, "cue.mod/module.cue")?;
            let resolved = cache.resolve(&mf)?;
            Ok(RegistryResolver { cache, resolved })
        }
    }

    impl ModuleResolver for RegistryResolver {
        fn resolve(&self, import_path: &str) -> Result<Option<ResolvedPackage>, String> {
            let Some((m, dir)) = self
                .resolved
                .locate_package(&self.cache, import_path)
                .map_err(|e| e.to_string())?
            else {
                return Ok(None);
            };
            let root = self.cache.fetch(&m).map_err(|e| e.to_string())?;
            let rel = dir
                .strip_prefix(&root)
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .replace('\\', "/");
            Ok(Some(
                ResolvedPackage::new(m.to_string(), Arc::new(OsFs::new(&root)), "", rel)
                    .with_display_root(root.to_string_lossy()),
            ))
        }
    }
}

#[cfg(feature = "registry")]
pub use registry::RegistryResolver;
