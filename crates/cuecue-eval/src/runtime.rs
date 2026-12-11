//! The public entry point: register packages, compile them, evaluate and export.

use std::sync::Arc;

use cuecue_syntax::{Ast, FileId, parse_file};

use crate::builtin::Registry;
use crate::compile::{CompileError, Compiler, SourceFile};
use crate::engine::{Engine, PkgEntry};
use crate::export::ExportError;
use crate::ir::{PkgId, Pos};
use crate::label::Label;
use crate::store::VertexId;

/// An evaluation runtime: all packages of one evaluation and their values.
#[derive(Debug, Clone)]
pub struct Runtime {
    pub(crate) eng: Engine,
    legacy_embed: bool,
}

impl Runtime {
    pub fn new(registry: Registry) -> Runtime {
        Runtime {
            eng: Engine::new(Arc::new(registry)),
            legacy_embed: false,
        }
    }

    /// Sets the language version (`language: version:` of `cue.mod/module.cue`) for packages
    /// compiled from now on. Versions before v0.18.0 use the old embedding rule: fields next to
    /// an embedded definition are allowed. Unparsable versions count as current.
    pub fn set_language_version(&mut self, version: &str) {
        let mut parts = version.trim_start_matches('v').split('.');
        let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let minor: u32 = parts
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or(u32::MAX);
        self.legacy_embed = major == 0 && minor < 18;
    }

    /// Reserves a package id for an import path (so packages can be compiled in any order).
    pub fn declare_package(&mut self, path: &str) -> PkgId {
        if let Some(i) = self.eng.pkgs.iter().position(|p| p.path == path) {
            return PkgId(u32::try_from(i).unwrap_or(u32::MAX));
        }
        let builtin = self.eng.registry.package_index(path);
        self.eng.pkgs.push(PkgEntry {
            path: path.to_owned(),
            files: Vec::new(),
            builtin,
            scope: String::new(),
            root: None,
        });
        PkgId(u32::try_from(self.eng.pkgs.len() - 1).unwrap_or(u32::MAX))
    }

    /// The id of a builtin package, if the registry has it.
    pub fn builtin_package(&mut self, path: &str) -> Option<PkgId> {
        let idx = self.eng.registry.package_index(path)?;
        if let Some(i) = self.eng.pkgs.iter().position(|p| p.path == path) {
            return Some(PkgId(u32::try_from(i).unwrap_or(u32::MAX)));
        }
        let id = self.declare_package(path);
        if let Some(src) = self.eng.registry.package_cue(idx).map(str::to_owned) {
            let p = parse_file(&src, FileId(u32::MAX));
            let files = [SourceFile {
                file: u32::MAX,
                ast: &p.ast,
                src: &src,
            }];
            let _ = self.compile_package(id, path, &files, &|_| None);
        }
        Some(id)
    }

    /// Compiles the files of package `id`. `scope` scopes hidden labels (the package path);
    /// `imports` maps import paths to packages.
    pub fn compile_package(
        &mut self,
        id: PkgId,
        scope: &str,
        files: &[SourceFile<'_>],
        imports: &dyn Fn(&str) -> Option<PkgId>,
    ) -> Vec<CompileError> {
        let registry = self.eng.registry.clone();
        let empty = Ast::default();
        let (exprs, errors) = {
            let mut c = Compiler::new(
                &mut self.eng.prog,
                &mut self.eng.int,
                &registry,
                scope,
                imports,
                &empty,
            );
            c.legacy_embed = self.legacy_embed;
            let exprs = c.compile_files(files);
            (exprs, c.errors)
        };
        if let Some(p) = self.eng.pkgs.get_mut(id.0 as usize) {
            p.files.extend(exprs);
            scope.clone_into(&mut p.scope);
        }
        errors
    }

    /// The value of a package.
    pub fn root(&mut self, id: PkgId) -> VertexId {
        self.eng.pkg_root(id)
    }

    /// Exports a value as compact JSON.
    pub fn export_json(&mut self, v: VertexId) -> Result<String, Vec<ExportError>> {
        self.eng.export_json(v)
    }

    /// Looks up a field path below `v` (`a.b.#c`, `_h` hidden fields of `v`'s package),
    /// evaluating only what is needed.
    pub fn lookup_path(&mut self, v: VertexId, path: &[&str]) -> Option<VertexId> {
        let mut root = v;
        while let Some(p) = self.eng.store.v(root).parent {
            root = p;
        }
        let scope = self
            .eng
            .pkgs
            .iter()
            .find(|p| p.root == Some(root))
            .map_or_else(String::new, |p| p.scope.clone());
        let mut cur = v;
        for name in path {
            let l = Label::ident(&mut self.eng.int, name, &scope);
            cur = self.eng.lookup(cur, l, Pos::NONE, false).ok()?;
        }
        Some(cur)
    }

    /// Formats a label path as CUE does in messages (`a.b."c-d"`).
    pub fn path_string(&self, path: &[Label]) -> String {
        self.eng.path_string(path)
    }

    /// The engine, for crates that build on the evaluator.
    pub fn engine(&mut self) -> &mut Engine {
        &mut self.eng
    }
}
