//! Package loading for one editor session. The loader applies unsaved
//! buffers before package selection, parsing and import resolution.
mod registry;

use super::session::Session;
use cuecue::{Context, Instance, LoadConfig, Loader, OsFs};
use cuecue_stdlib::net::{path_escape, path_unescape};
use registry::Registry;
use std::path::{Path, PathBuf};

pub(super) fn path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = path
        .strip_prefix("localhost/")
        .map_or_else(|| path.to_owned(), |p| format!("/{p}"));
    let path = PathBuf::from(path_unescape(&path).ok()?.as_ref());
    path.is_absolute().then_some(path)
}

pub(super) struct Package {
    pub key: String,
    pub instance: Option<Instance>,
    pub root: PathBuf,
}

fn module_dir(file: &Path) -> Option<&Path> {
    file.ancestors()
        .skip(1)
        .find(|p| p.join("cue.mod").exists())
}

impl Session {
    fn overlays<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = (String, &'a str)> {
        self.docs.iter().filter_map(move |(uri, doc)| {
            let file = path(uri)?;
            let relative = file.strip_prefix(root).ok()?;
            Some((
                relative.to_string_lossy().replace('\\', "/"),
                doc.text.as_str(),
            ))
        })
    }

    fn loader<'a>(
        &self,
        fs: &'a OsFs,
        root: &Path,
        mut cfg: LoadConfig,
        registry: &'a Registry<'_>,
    ) -> Loader<'a> {
        for (key, text) in self.overlays(root) {
            cfg.overlay.entry(key).or_insert_with(|| text.to_owned());
        }
        Loader::with_config(fs, cfg)
            .with_cache(self.cache.clone())
            .with_resolver(registry)
    }

    pub(super) fn parse_document(&self, uri: &str, src: &str) -> cuecue_syntax::ParseResult {
        let mut opts = cuecue_syntax::ParseOptions::default().with_node_comments();
        if let Some(file) = path(uri)
            && let Some(root) = module_dir(&file)
        {
            let fs = OsFs::new(root);
            let registry = Registry::new(self, root);
            let loader = self.loader(&fs, root, LoadConfig::new(""), &registry);
            if let Some(version) = loader.module().and_then(|m| m.language_version.as_ref()) {
                opts = opts.with_version(version.clone());
            }
        }
        cuecue_syntax::parse_file_with(src, cuecue_syntax::FileId(0), &opts)
    }

    pub(super) fn package(&self, uri: &str, text: &str) -> Result<Package, cuecue::LoadError> {
        self.load_package(uri, text, false)
    }

    pub(super) fn source_package(
        &self,
        uri: &str,
        text: &str,
    ) -> Result<Package, cuecue::LoadError> {
        self.load_package(uri, text, true)
    }

    fn load_package(
        &self,
        uri: &str,
        text: &str,
        partial: bool,
    ) -> Result<Package, cuecue::LoadError> {
        let single = || Package {
            key: uri.to_owned(),
            instance: None,
            root: PathBuf::new(),
        };
        let Some(file) = path(uri) else {
            return Ok(single());
        };
        let Some(dir) = file.parent() else {
            return Ok(single());
        };
        let parsed = cuecue_syntax::parse_file(text, cuecue_syntax::FileId(0));
        let Some(name) = parsed
            .ast
            .file
            .package
            .map(|n| parsed.ast.name(n.name))
            .filter(|n| *n != "_")
        else {
            return Ok(single());
        };
        let root = module_dir(&file).unwrap_or(dir);
        let relative = |p: &Path| {
            p.strip_prefix(root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        };
        let Some(key) = relative(&file) else {
            return Ok(single());
        };
        let mut cfg = LoadConfig::new(relative(dir).unwrap_or_default()).with_package(name);
        cfg.tests = key.ends_with("_test.cue");
        cfg.tools = key.ends_with("_tool.cue");
        cfg.overlay.insert(key.clone(), text.to_owned());
        let fs = OsFs::new(root);
        let registry = Registry::new(self, root);
        let loader = self.loader(&fs, root, cfg, &registry);
        for (mut inst, err) in loader.load_each(&[])? {
            if inst.files.iter().any(|f| f.path == key)
                || (partial && inst.invalid_files.iter().any(|f| f.path == key))
            {
                // Batch loading stops before resolving imports on syntax errors.
                // The editor can still use every complete import declaration.
                if partial && err.is_some() {
                    for f in inst.files.iter().chain(&inst.invalid_files) {
                        for path in &f.imports {
                            if !inst.imports.iter().any(|(k, _)| k == path)
                                && cuecue::builtin_source(path).is_none()
                                && let Ok(import) = loader.load_import(path)
                            {
                                inst.imports.push((path.clone(), import.into()));
                            }
                        }
                    }
                } else if let Some(err) = err
                    && inst.invalid_files.is_empty()
                {
                    return Err(err);
                }
                return Ok(Package {
                    key,
                    instance: Some(inst),
                    root: root.to_owned(),
                });
            }
        }
        Ok(single())
    }
}

impl Package {
    // A module can contain unopened packages which import the edited file.
    // Only evaluate packages whose input graph contains a target declaration.
    pub(super) fn importers(
        &self,
        session: &Session,
        files: &std::collections::HashSet<String>,
    ) -> Result<Vec<Instance>, cuecue::LoadError> {
        let Some(current) = &self.instance else {
            return Ok(Vec::new());
        };
        if current.module.is_none() || files.is_empty() {
            return Ok(Vec::new());
        }
        let fs = OsFs::new(&self.root);
        let mut cfg = LoadConfig::new("").with_package("*");
        for file in session
            .docs
            .keys()
            .filter_map(|u| path(u))
            .filter(|p| p.starts_with(&self.root))
        {
            let name = file.to_string_lossy();
            cfg.tests |= name.ends_with("_test.cue");
            cfg.tools |= name.ends_with("_tool.cue");
        }
        let registry = Registry::new(session, &self.root);
        let instances = session
            .loader(&fs, &self.root, cfg, &registry)
            .load_each(&["./...".to_owned()])?;
        Ok(instances
            .into_iter()
            .filter_map(|(inst, _)| {
                ((inst.key() != current.key()
                    || inst
                        .files
                        .iter()
                        .any(|f| !current.files.iter().any(|c| c.path == f.path)))
                    && inst.dependencies().files.iter().any(|f| files.contains(f)))
                .then_some(inst)
            })
            .collect())
    }

    pub(super) fn build(
        &self,
        ctx: &mut Context,
        text: &str,
    ) -> Result<cuecue::Value, cuecue::Error> {
        if let Some(inst) = &self.instance {
            ctx.set_dir(&inst.dir, None);
            ctx.build(inst)
        } else {
            ctx.compile_source(&self.key, text)
        }
    }

    pub(super) fn uri(&self, file: &str, session: &Session) -> String {
        if self.instance.is_none() {
            return self.key.clone();
        }
        // Dependency paths are absolute. Path::join preserves their cache root.
        let full = self.root.join(file);
        if let Some(u) = session
            .docs
            .keys()
            .find(|u| path(u).as_ref() == Some(&full))
        {
            return u.clone();
        }
        let escaped = full
            .to_string_lossy()
            .split('/')
            .map(path_escape)
            .collect::<Vec<_>>()
            .join("/");
        format!("file://{escaped}")
    }
}
