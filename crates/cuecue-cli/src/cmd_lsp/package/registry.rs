//! Resolve editor imports from the local module cache and module replacements.
//! Opening a document must never start a registry download.
use super::Session;
use cuecue_load::{ModuleResolver, RegistryResolver, ResolvedPackage};
use cuecue_registry::{Env, MainModule, ModFile, ModuleCache};
use std::path::Path;
use std::sync::OnceLock;

pub(super) struct Registry<'a> {
    session: &'a Session,
    root: &'a Path,
    env: Env,
    resolver: OnceLock<Result<Option<RegistryResolver>, String>>,
}

impl<'a> Registry<'a> {
    pub(super) fn new(session: &'a Session, root: &'a Path) -> Self {
        Self {
            session,
            root,
            env: Env::process(),
            resolver: OnceLock::new(),
        }
    }

    fn load(&self) -> Result<Option<RegistryResolver>, cuecue_registry::Error> {
        const MODULE: &str = "cue.mod/module.cue";
        let overlay = |name: &str| {
            self.session
                .overlays(self.root)
                .find_map(|(path, text)| (path == name).then_some(text.as_bytes()))
        };
        let disk;
        let src = if let Some(text) = overlay(MODULE) {
            text
        } else if let Ok(bytes) = std::fs::read(self.root.join(MODULE)) {
            disk = bytes;
            &disk
        } else {
            return Ok(None);
        };
        let base = ModFile::parse_non_strict(src, MODULE)?;
        let main =
            MainModule::load_with_overlay(self.root, base, overlay("cue.mod/local-module.cue"))?;
        if main.file().deps.is_empty() {
            return Ok(None);
        }
        let cache = ModuleCache::with_env(self.env.clone(), true)?;
        RegistryResolver::for_main(cache, main).map(Some)
    }

    fn get(&self) -> Result<Option<&RegistryResolver>, String> {
        self.resolver
            .get_or_init(|| self.load().map_err(|e| e.to_string()))
            .as_ref()
            .map(Option::as_ref)
            .map_err(Clone::clone)
    }
}

impl ModuleResolver for Registry<'_> {
    fn resolve(&self, path: &str) -> Result<Option<ResolvedPackage>, String> {
        let Some(resolver) = self.get()? else {
            return Ok(None);
        };
        let Some(mut package) = resolver.resolve(path)? else {
            return Ok(None);
        };
        // A replaceWith directory can have a relative path such as ../lib.
        let root = Path::new(&package.display_root);
        if root.is_relative()
            || root
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            package.display_root = root
                .canonicalize()
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned();
        }
        let files = self
            .session
            .overlays(Path::new(&package.display_root))
            .map(|(key, text)| (key, text.to_owned()))
            .collect();
        Ok(Some(package.with_overlay(files)))
    }

    fn canonical_import(&self, importer: &str, path: &str) -> Result<String, String> {
        match self.get()? {
            Some(resolver) => resolver.canonical_import(importer, path),
            None => Ok(path.to_owned()),
        }
    }

    fn missing_hint(&self, path: &str) -> String {
        self.get()
            .ok()
            .flatten()
            .map_or_else(String::new, |resolver| resolver.missing_hint(path))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Package;
    use super::*;
    use cuecue::{LoadConfig, OsFs};
    use std::fs;

    #[test]
    fn imports_cached_module_with_editor_overlays() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("cuecue-editor-cache-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let dir = dir.canonicalize()?;
        let root = dir.join("main");
        let cache = dir.join("cache");
        let dep = cache.join("mod/extract/example.org/lib@v0.1.0");
        let metadata = cache.join("mod/download/example.org/lib/@v");
        for path in [root.join("cue.mod"), dep.join("cue.mod"), metadata.clone()] {
            fs::create_dir_all(path)?;
        }
        let lib = "module: \"example.org/lib@v0\"\nlanguage: version: \"v0.18.0\"\n";
        fs::write(metadata.join("v0.1.0.mod"), lib)?;
        fs::write(dep.join("cue.mod/module.cue"), lib)?;
        let source = dep.join("sample file.cue");
        let saved = "package lib\nx: 1\n";
        fs::write(&source, saved)?;
        let module = root.join("cue.mod/module.cue");
        let main = "module: \"example.org/main@v0\"\nlanguage: version: \"v0.18.0\"\n";
        fs::write(&module, main)?;
        fs::write(
            root.join("a.cue"),
            "package main\nimport \"example.org/lib\"\ny: lib.x\n",
        )?;
        let mut session = Session::default();
        let uri = |p: &Path| format!("file://{}", p.display()).replace(' ', "%20");
        session.docs.entry(uri(&module)).or_default().text =
            format!("{main}deps: \"example.org/lib@v0\": v: \"v0.1.0\"\n");
        let edited = "package lib\nx: 2\n";
        session.docs.entry(uri(&source)).or_default().text = edited.to_owned();
        let check = |session: &Session,
                     expected: &str,
                     path: &Path|
         -> Result<(), Box<dyn std::error::Error>> {
            let mut registry = Registry::new(session, &root);
            registry.env = Env::from_vars([("CUE_CACHE_DIR", cache.to_string_lossy())]);
            let fs = OsFs::new(&root);
            let inst = session
                .loader(&fs, &root, LoadConfig::new(""), &registry)
                .load(&[])?
                .remove(0);
            let package = Package {
                key: "a.cue".to_owned(),
                instance: Some(inst.clone()),
                root: root.clone(),
            };
            let imported = &inst.imports[0].1.files[0];
            assert_eq!(imported.src, expected);
            assert_eq!(package.uri(&imported.path, session), uri(path));
            Ok(())
        };
        check(&session, edited, &source)?;
        session.docs.remove(&uri(&source));
        check(&session, saved, &source)?;

        let replacement = dir.join("local");
        fs::create_dir_all(replacement.join("cue.mod"))?;
        fs::write(replacement.join("cue.mod/module.cue"), lib)?;
        let local_file = replacement.join("x.cue");
        let local_src = "package lib\nx: 3\n";
        fs::write(&local_file, local_src)?;
        let local = uri(&root.join("cue.mod/local-module.cue"));
        session.docs.entry(local.clone()).or_default().text =
            "deps: \"example.org/lib@v0\": replaceWith: \"../local\"\n".to_owned();
        check(&session, local_src, &local_file)?;
        session.docs.remove(&local);
        check(&session, saved, &source)?;
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
