//! The evaluation context: loaded files, compiled packages and their values.

use std::collections::HashMap;

use cuecue_eval::builtin::Registry;
use cuecue_eval::{Bottom, ExportError, Exported, PkgId, Pos, Runtime, SourceFile, VertexId};
use cuecue_load::{FileSystem, Instance, Loader};
use cuecue_syntax::SourceMap;

use crate::error::{Diagnostic, Error};

/// A value in a [`Context`] (a cheap handle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Value(pub(crate) VertexId);

struct SrcFile {
    display: String,
    map: SourceMap,
}

/// Holds everything one evaluation needs. Values are handles into it.
pub struct Context {
    pub(crate) rt: Runtime,
    files: Vec<SrcFile>,
    pkgs: HashMap<String, PkgId>,
    anon: u32,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}

impl Default for Context {
    fn default() -> Self {
        Context::new()
    }
}

impl Context {
    /// A context with the predeclared builtins and the standard library.
    pub fn new() -> Context {
        let mut reg = Registry::with_core();
        cuecue_pkg::register_all(&mut reg);
        Context::with_registry(reg)
    }

    /// A context with the given builtin packages (stdlib, host packages).
    pub fn with_registry(registry: Registry) -> Context {
        Context {
            rt: Runtime::new(registry),
            files: Vec::new(),
            pkgs: HashMap::new(),
            anon: 0,
        }
    }

    /// Loads the instances named by `cue`-style positional arguments, relative to `cwd`.
    pub fn load(
        &mut self,
        fs: &dyn FileSystem,
        cwd: &str,
        args: &[String],
    ) -> Result<Vec<Value>, Error> {
        self.load_with(&Loader::new(fs, cwd), args)
    }

    /// Loads instances with a configured loader (tags, package, overlay, resolver, cache:
    /// see [`LoadConfig`](cuecue_load::LoadConfig)).
    pub fn load_with(&mut self, loader: &Loader<'_>, args: &[String]) -> Result<Vec<Value>, Error> {
        let insts = loader
            .load_args(args)
            .map_err(|e| Error::msg(e.to_string()))?;
        insts.iter().map(|i| self.build(i)).collect()
    }

    /// Builds an instance loaded by the host (who may keep it for
    /// [`Instance::fingerprint`]/[`Instance::dependencies`]).
    pub fn build(&mut self, inst: &Instance) -> Result<Value, Error> {
        let id = self.compile_instance(inst, None)?;
        Ok(Value(self.rt.root(id)))
    }

    /// Compiles a single file without imports of non-builtin packages.
    pub fn compile_str(&mut self, name: &str, src: &str) -> Result<Value, Error> {
        let fs: cuecue_load::MemFs = [(name.to_owned(), src.to_owned())].into_iter().collect();
        let v = self.load(&fs, "", &[name.to_owned()])?;
        v.into_iter()
            .next()
            .ok_or_else(|| Error::msg("no instance"))
    }

    /// Looks up a field path such as `a.b.#c`.
    pub fn lookup(&mut self, v: Value, path: &str) -> Option<Value> {
        let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
        self.rt.lookup_path(v.0, &parts).map(Value)
    }

    /// Exports a value as data (bytes stay bytes), for encoders other than JSON.
    pub fn export(&mut self, v: Value) -> Result<Exported, Error> {
        self.rt
            .engine()
            .export(v.0)
            .map_err(|errs| self.error(errs))
    }

    /// Exports a value as compact JSON (`cue export --out json`).
    pub fn export_json(&mut self, v: Value) -> Result<String, Error> {
        self.rt.export_json(v.0).map_err(|errs| self.error(errs))
    }

    pub(crate) fn error(&self, errs: Vec<ExportError>) -> Error {
        let mut diagnostics = Vec::new();
        for e in errs {
            let path = e.err.path.as_deref().unwrap_or(&e.path);
            let path = self.rt.path_string(path);
            self.push_bottom(&mut diagnostics, &path, &e.err);
        }
        Error { diagnostics }
    }

    fn push_bottom(&self, out: &mut Vec<Diagnostic>, path: &str, b: &Bottom) {
        out.push(Diagnostic {
            path: path.to_owned(),
            msg: b.msg.clone(),
            positions: self.positions(&b.pos),
            incomplete: b.is_incomplete(),
        });
        for c in &b.children {
            self.push_bottom(out, path, c);
        }
    }

    fn positions(&self, ps: &[Pos]) -> Vec<String> {
        let mut v: Vec<(usize, u32, String)> = ps
            .iter()
            .filter_map(|p| {
                let f = self.files.get(p.file as usize)?;
                let lc = f.map.line_col(p.offset);
                Some((
                    p.file as usize,
                    p.offset,
                    format!("{}:{}:{}", f.display, lc.line, lc.col),
                ))
            })
            .collect();
        v.sort();
        v.dedup_by(|a, b| a.2 == b.2);
        v.into_iter().map(|x| x.2).collect()
    }

    fn compile_instance(&mut self, inst: &Instance, key: Option<&str>) -> Result<PkgId, Error> {
        let key = if let Some(k) = key {
            k.to_owned()
        } else {
            self.anon += 1;
            format!("main:{}", self.anon)
        };
        let id = self.rt.declare_package(&key);
        self.pkgs.insert(key.clone(), id);
        let mut diags = Vec::new();
        for f in &inst.files {
            for d in &f.parsed.diagnostics {
                diags.push(Diagnostic {
                    path: String::new(),
                    msg: d.message.clone(),
                    positions: vec![format!(
                        "./{}:{}:{}",
                        f.path,
                        SourceMap::new(&f.src).line_col(d.span.start).line,
                        SourceMap::new(&f.src).line_col(d.span.start).col
                    )],
                    incomplete: false,
                });
            }
        }
        if !diags.is_empty() {
            return Err(Error { diagnostics: diags });
        }
        let mut map: HashMap<String, PkgId> = HashMap::new();
        for f in &inst.files {
            for imp in &f.imports {
                if map.contains_key(imp) {
                    continue;
                }
                let pid = if let Some(p) = self.rt.builtin_package(imp) {
                    p
                } else if let Some(dep) = inst.import(imp) {
                    let k = dep.key();
                    match self.pkgs.get(&k) {
                        Some(&p) => p,
                        None => self.compile_instance(dep, Some(&k))?,
                    }
                } else {
                    return Err(Error::msg(format!("cannot find package \"{imp}\"")));
                };
                map.insert(imp.clone(), pid);
            }
        }
        let base = u32::try_from(self.files.len()).unwrap_or(u32::MAX);
        for f in &inst.files {
            self.files.push(SrcFile {
                display: format!("./{}", f.path),
                map: SourceMap::new(&f.src),
            });
        }
        let srcs: Vec<SourceFile<'_>> = inst
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| SourceFile {
                file: base + u32::try_from(i).unwrap_or(0),
                ast: &f.parsed.ast,
                src: &f.src,
            })
            .collect();
        let scope = if inst.import_path.is_empty() {
            key.as_str()
        } else {
            inst.import_path.as_str()
        };
        self.rt
            .set_language_version(inst.language_version.as_deref().unwrap_or(""));
        let errs = self
            .rt
            .compile_package(id, scope, &srcs, &|p| map.get(p).copied());
        if !errs.is_empty() {
            let diagnostics = errs
                .iter()
                .map(|e| Diagnostic {
                    path: e.path.clone(),
                    msg: e.msg.clone(),
                    positions: self.positions(&[e.pos]),
                    incomplete: false,
                })
                .collect();
            return Err(Error { diagnostics });
        }
        Ok(id)
    }
}
