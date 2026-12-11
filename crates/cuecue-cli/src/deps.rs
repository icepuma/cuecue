//! Packages of the main module's dependencies, from the module cache and registry (Go's
//! `getLazyRegistry`: nothing is set up until an import needs it).

use std::path::PathBuf;
use std::sync::OnceLock;

use cuecue_load::{ModuleResolver, RegistryResolver, ResolvedPackage};
use cuecue_registry::{ModFile, ModuleCache};

/// Resolves imports through the dependencies of the module containing `cwd`.
pub(crate) struct Deps {
    cwd: PathBuf,
    resolver: OnceLock<Result<Option<RegistryResolver>, String>>,
}

impl Deps {
    pub(crate) fn new(cwd: PathBuf) -> Self {
        Deps {
            cwd,
            resolver: OnceLock::new(),
        }
    }

    /// The resolver; `None` outside a module or for a module without dependencies, which needs
    /// no registry.
    fn init(&self) -> Result<Option<RegistryResolver>, String> {
        let Some(root) = self
            .cwd
            .ancestors()
            .find(|d| d.join("cue.mod").join("module.cue").is_file())
        else {
            return Ok(None);
        };
        let Ok(data) = std::fs::read(root.join("cue.mod").join("module.cue")) else {
            return Ok(None);
        };
        // The loader reports invalid module files itself.
        let Ok(mf) = ModFile::parse_non_strict(&data, "cue.mod/module.cue") else {
            return Ok(None);
        };
        if mf.deps.is_empty() {
            return Ok(None);
        }
        let cache = ModuleCache::lazy_from_env().map_err(|e| e.to_string())?;
        RegistryResolver::for_module(cache, &data)
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

impl ModuleResolver for Deps {
    fn resolve(&self, import_path: &str) -> Result<Option<ResolvedPackage>, String> {
        match self.resolver.get_or_init(|| self.init()) {
            Ok(Some(r)) => r.resolve(import_path),
            Ok(None) => Ok(None),
            Err(e) => Err(e.clone()),
        }
    }
}
