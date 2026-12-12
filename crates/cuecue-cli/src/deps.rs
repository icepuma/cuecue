//! Packages of the main module's dependencies, from the module cache and registry (Go's
//! `getLazyRegistry`: no registry is set up until an import needs it).

use std::path::Path;
use std::sync::OnceLock;

use cuecue_load::{AbsolutePackage, ModuleResolver, RegistryResolver, ResolvedPackage};
use cuecue_registry::{ImportPath, MainModule, ModFile, ModuleCache, semver};

/// Resolves imports through the dependencies of the module containing a directory.
pub(crate) struct Deps {
    /// The root of the loader's file system.
    fs_root: std::path::PathBuf,
    /// The main module, if it has dependencies (which need the registry).
    main: Option<MainModule>,
    resolver: OnceLock<Result<RegistryResolver, String>>,
}

impl Deps {
    /// Sets up the main module containing `cwd` as `cue/load` does: its `module.cue`, overlaid
    /// by `cue.mod/local-module.cue`, with module replaces checked now.
    pub(crate) fn new(fs_root: &Path, cwd: &Path) -> Result<Self, String> {
        let main = Self::main(cwd)?;
        Ok(Deps {
            fs_root: fs_root.to_owned(),
            main,
            resolver: OnceLock::new(),
        })
    }

    fn main(cwd: &Path) -> Result<Option<MainModule>, String> {
        let Some(root) = cwd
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
        let main = MainModule::load(root, mf).map_err(|e| e.to_string())?;
        Ok((!main.file().deps.is_empty()).then_some(main))
    }

    fn resolver(&self) -> Option<&Result<RegistryResolver, String>> {
        let main = self.main.as_ref()?;
        Some(self.resolver.get_or_init(|| {
            let cache = ModuleCache::lazy_from_env().map_err(|e| e.to_string())?;
            RegistryResolver::for_main(cache, main.clone()).map_err(|e| e.to_string())
        }))
    }
}

impl ModuleResolver for Deps {
    fn resolve(&self, import_path: &str) -> Result<Option<ResolvedPackage>, String> {
        match self.resolver() {
            Some(Ok(r)) => r.resolve(import_path),
            Some(Err(e)) => Err(e.clone()),
            None => Ok(None),
        }
    }

    fn canonical_import(&self, importer: &str, import_path: &str) -> Result<String, String> {
        match self.resolver() {
            Some(Ok(r)) => r.canonical_import(importer, import_path),
            Some(Err(e)) => Err(e.clone()),
            None => Ok(import_path.to_owned()),
        }
    }

    /// Go's `loadAbsPackage`: the module is loaded from the cache as published, without any
    /// `cue.mod/local-module.cue` it may contain.
    fn absolute_package(&self, package: &str) -> Result<AbsolutePackage, String> {
        let s = |e: cuecue_registry::Error| e.to_string();
        let cache = ModuleCache::lazy_from_env().map_err(s)?;
        let (mv, root) = cuecue_registry::resolve_absolute_package(&cache, package).map_err(s)?;
        let path = root.join("cue.mod").join("module.cue");
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        let mf = ModFile::parse(&data, &path.display().to_string()).map_err(s)?;
        let main = MainModule::published(&root, mf).map_err(s)?;
        let resolver = RegistryResolver::for_main(cache, main).map_err(s)?;
        let mut ip = ImportPath::parse(package);
        semver::major(mv.version()).clone_into(&mut ip.version);
        let module_root = root
            .strip_prefix(&self.fs_root)
            .unwrap_or(&root)
            .to_string_lossy()
            .replace('\\', "/");
        Ok(AbsolutePackage {
            import_path: ip.to_string(),
            module_root,
            resolver: Box::new(resolver),
        })
    }

    fn missing_hint(&self, import_path: &str) -> String {
        self.main
            .as_ref()
            .map_or_default(|m| m.missing_hint(import_path))
    }
}
