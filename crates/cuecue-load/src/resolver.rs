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

    /// Apply unsaved files to this dependency, relative to the root of its filesystem.
    #[must_use]
    pub fn with_overlay(mut self, files: std::collections::BTreeMap<String, String>) -> Self {
        if !files.is_empty() {
            self.fs = Arc::new(crate::fs::LayeredFs {
                base: self.fs,
                files,
            });
        }
        self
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
    /// no dependency provides it. An import path without a major version takes the main
    /// module's default. Errors are messages like `cue`'s (`ambiguous import: ...`).
    fn resolve(&self, import_path: &str) -> Result<Option<ResolvedPackage>, String>;

    /// How a package of dependency `importer` refers to `import_path`, so that every importer
    /// shares one instance per package (Go's `Package.CanonicalImportPath`): the canonical
    /// path, with the major version of the module providing it. By default, `import_path`.
    fn canonical_import(&self, importer: &str, import_path: &str) -> Result<String, String> {
        let _ = importer;
        Ok(import_path.to_owned())
    }

    /// Text appended to "cannot find module providing package" errors, such as Go's hint for
    /// a dependency that `cue.mod/local-module.cue` drops; empty by default.
    fn missing_hint(&self, import_path: &str) -> String {
        let _ = import_path;
        String::new()
    }

    /// The module providing `package`, a package path with a version query
    /// (`foo.com/bar@v1.2.3`, `@v1.latest`, `@latest`), set up to be loaded as the main module
    /// (Go's `loadAbsPackage`). By default there is no registry to ask.
    fn absolute_package(&self, package: &str) -> Result<AbsolutePackage, String> {
        Err(format!("cannot resolve {package:?}: no module registry"))
    }
}

/// A module from the registry loaded as the main module, for a package argument with an
/// absolute version ([`ModuleResolver::absolute_package`]).
pub struct AbsolutePackage {
    /// The package argument with only the module's major version (`foo.com/bar@v1:baz`).
    pub import_path: String,
    /// The module root, in the loader's file system.
    pub module_root: String,
    /// Resolves the module's own dependencies.
    pub resolver: Box<dyn ModuleResolver>,
}

impl std::fmt::Debug for AbsolutePackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbsolutePackage")
            .field("import_path", &self.import_path)
            .field("module_root", &self.module_root)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "registry")]
mod registry {
    use std::sync::Arc;

    use cuecue_registry::{Imports, MainModule, ModuleCache, Version};

    use super::{ModuleResolver, ResolvedPackage};
    use crate::fs::OsFs;

    /// A [`ModuleResolver`] over the CUE module cache and registry, via `cuecue-registry`.
    #[derive(Debug)]
    pub struct RegistryResolver {
        cache: ModuleCache,
        imports: Imports,
        main: Option<MainModule>,
    }

    impl RegistryResolver {
        /// Use the module's declared dependencies to resolve package imports.
        ///
        /// ```
        /// use cuecue_load::{ModuleResolver, RegistryResolver};
        /// use cuecue_registry::{ModFile, ModuleCache};
        ///
        /// let cache = ModuleCache::offline(std::env::temp_dir());
        /// let src = br#"module: "example.com/main@v0", language: version: "v0.9.0""#;
        /// let file = ModFile::parse(src, "module.cue")?;
        /// let imports = cache.imports(&file)?;
        /// let resolver = RegistryResolver::new(cache, imports);
        /// assert!(resolver.resolve("example.com/other/pkg")?.is_none());
        /// # Ok::<(), Box<dyn std::error::Error>>(())
        /// ```
        pub fn new(cache: ModuleCache, imports: Imports) -> RegistryResolver {
            RegistryResolver {
                cache,
                imports,
                main: None,
            }
        }

        /// Resolves imports through the dependencies of a main module (see
        /// [`MainModule::load`]), with its module replaces; modules are fetched as imports
        /// need them.
        pub fn for_main(
            cache: ModuleCache,
            main: MainModule,
        ) -> Result<RegistryResolver, cuecue_registry::Error> {
            let imports = cache.main_imports(&main)?;
            Ok(RegistryResolver {
                cache,
                imports,
                main: Some(main),
            })
        }

        /// A module as [`ResolvedPackage::module`] names it: `path@vX.Y.Z`, or `path@vN` for a
        /// replace-only dependency without a version.
        fn module(m: &str) -> Result<Version, String> {
            Version::parse(m)
                .or_else(|_| Version::new(m, ""))
                .map_err(|e| e.to_string())
        }
    }

    impl ModuleResolver for RegistryResolver {
        fn resolve(&self, import_path: &str) -> Result<Option<ResolvedPackage>, String> {
            let Some(l) = self
                .imports
                .locate_package(&self.cache, None, import_path)?
            else {
                return Ok(None);
            };
            let rel = l
                .dir
                .strip_prefix(&l.root)
                .unwrap_or(std::path::Path::new(""))
                .to_string_lossy()
                .replace('\\', "/");
            Ok(Some(
                ResolvedPackage::new(l.module.to_string(), Arc::new(OsFs::new(&l.root)), "", rel)
                    .with_display_root(l.root.to_string_lossy()),
            ))
        }

        fn canonical_import(&self, importer: &str, import_path: &str) -> Result<String, String> {
            let importer = Self::module(importer)?;
            self.imports
                .canonical_import(&self.cache, &importer, import_path)
        }

        fn missing_hint(&self, import_path: &str) -> String {
            self.main
                .as_ref()
                .map_or_default(|m| m.missing_hint(import_path))
        }
    }
}

#[cfg(feature = "registry")]
pub use registry::RegistryResolver;
