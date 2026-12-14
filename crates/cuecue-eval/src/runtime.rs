//! The public entry point: register packages, compile them, evaluate and export.

mod host;
mod length;
pub(crate) mod transfer;
pub use transfer::Imported;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cuecue_syntax::{Ast, FileId, ParseOptions, parse_file, parse_file_with};

use crate::builtin::Registry;
use crate::compile::{CompileError, Compiler, Injection, SourceFile};
use crate::engine::{Engine, PkgEntry};
use crate::export::ExportError;
use crate::ir::{PkgId, Pos};
use crate::label::Label;
use crate::store::VertexId;

pub use host::HostExpr;

/// A one-way cancellation signal shared by a runtime and its host.
/// Cloning a token shares its signal. It is safe to cancel from another thread.
#[derive(Clone, Debug)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Stop evaluation at the next evaluator step. A running host builtin
    /// must return before the evaluator can observe the signal.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// An evaluation runtime: all packages of one evaluation and their values.
#[derive(Debug, Clone)]
pub struct Runtime {
    pub(crate) eng: Engine,
    legacy_embed: bool,
    /// The language version last set, at which `-e` expressions are parsed.
    language_version: String,
}

impl Runtime {
    /// The evaluation statistics counted so far (Go's `stats.Counts`).
    pub fn stats(&self) -> crate::Stats {
        self.eng.stats()
    }

    pub fn new(registry: Registry) -> Runtime {
        Self::from_engine(Engine::new(Arc::new(registry)))
    }

    /// Start with empty arenas, the host's builtins and fresh evaluation budgets.
    /// Builtins imported with transferred values belong to the old arena.
    #[must_use]
    pub fn fresh(&self) -> Self {
        let mut engine = Engine::new(Arc::clone(&self.eng.host_registry));
        engine.limits = self.eng.limits;
        engine.size_limits = self.eng.size_limits;
        engine.sort_fields = self.eng.sort_fields;
        Self::from_engine(engine)
    }

    /// Get the shared cancellation signal for this runtime.
    pub fn cancel_token(&mut self) -> CancelToken {
        self.eng
            .cancellation
            .get_or_insert_with(|| CancelToken(Arc::default()))
            .clone()
    }

    /// Sets host budgets for evaluations from now on. None are set by default, as Go has
    /// none; a host evaluating untrusted input opts in.
    pub fn set_limits(&mut self, limits: crate::Limits) {
        self.eng.limits = limits;
    }

    /// Reserved bytes counted against [`crate::SizeLimits::max_arena_bytes`].
    pub fn arena_bytes(&self) -> usize {
        self.eng.store.arena_bytes()
    }

    /// Limits applied to intermediate values as well as final results.
    pub fn size_limits(&self) -> crate::SizeLimits {
        self.eng.size_limits
    }

    /// Set arena and value size limits for subsequent evaluation.
    pub fn set_size_limits(&mut self, limits: crate::SizeLimits) {
        if self.eng.size_limits != limits {
            self.eng.invalidate_field_tracking();
            self.eng.size_limits = limits;
        }
    }

    /// The first exhausted budget or a cancellation request, if any.
    pub fn stop_reason(&self) -> Option<&'static str> {
        self.eng.stop_reason()
    }

    /// A runtime over an engine in use (a builtin call's, see `Call::with_runtime`).
    pub(crate) fn from_engine(eng: Engine) -> Runtime {
        Runtime {
            eng,
            legacy_embed: false,
            language_version: String::new(),
        }
    }

    pub(crate) fn into_engine(self) -> Engine {
        self.eng
    }

    /// Compiles data (JSON, YAML, ...) from now on: Go builds a data document as a file of
    /// fields (`astutil.ToFile`), never an embedding, so no language version's embedding rule
    /// applies to it. Off again restores the language version's rule.
    pub fn set_data_mode(&mut self, on: bool) {
        if on {
            self.legacy_embed = false;
        } else {
            self.set_language_version(&self.language_version.clone());
        }
    }

    /// Sets the language version (`language: version:` of `cue.mod/module.cue`) for packages
    /// compiled from now on. Versions before v0.18.0 use the old embedding rule: fields next to
    /// an embedded definition are allowed. Unparsable versions count as current.
    /// The language version set by [`Runtime::set_language_version`] (empty for the latest).
    pub fn language_version(&self) -> &str {
        &self.language_version
    }

    /// Go's `CUE_DEBUG=sortfields`: struct fields are ordered by name (indices first) instead
    /// of by the topological sort of their source order.
    pub fn set_sort_fields(&mut self, on: bool) {
        self.eng.sort_fields = on;
    }

    pub fn set_language_version(&mut self, version: &str) {
        let mut parts = version.trim_start_matches('v').split('.');
        let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let minor: u32 = parts
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or(u32::MAX);
        self.legacy_embed = major == 0 && minor < 18;
        version.clone_into(&mut self.language_version);
    }

    /// Reserves a package id for an import path (so packages can be compiled in any order).
    pub fn declare_package(&mut self, path: &str) -> PkgId {
        if let Some(i) = self
            .eng
            .pkgs
            .iter()
            .position(|p| !p.imported && p.path == path)
        {
            return PkgId(u32::try_from(i).unwrap_or(u32::MAX));
        }
        self.new_package(path)
    }

    /// Reserves a fresh package for a new build. Earlier values keep their original
    /// package IDs even if the source at the same path has changed.
    pub fn new_package(&mut self, path: &str) -> PkgId {
        let builtin = self.eng.registry.package_index(path);
        self.eng.pkgs.push(PkgEntry {
            imported: false,
            path: path.to_owned(),
            files: Vec::new(),
            builtin,
            scope: String::new(),
            root: None,
            outer: None,
            infer_builtins: false,
            values: Vec::new(),
        });
        PkgId(u32::try_from(self.eng.pkgs.len() - 1).unwrap_or(u32::MAX))
    }

    /// The id of a builtin package, if the registry has it.
    pub fn builtin_package(&mut self, path: &str) -> Option<PkgId> {
        let idx = self.eng.registry.package_index(path)?;
        if let Some(i) = self
            .eng
            .pkgs
            .iter()
            .position(|p| !p.imported && p.path == path)
        {
            return Some(PkgId(u32::try_from(i).unwrap_or(u32::MAX)));
        }
        let id = self.declare_package(path);
        if let Some(src) = self.eng.registry.package_cue(idx).map(str::to_owned) {
            let file = if self.eng.registry.package_source(idx).is_some() {
                let id = builtin_file(idx);
                self.set_file_name(id, path.to_owned());
                id
            } else {
                u32::MAX
            };
            let p = parse_file(&src, FileId(file));
            let files = [SourceFile {
                file,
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
        self.compile_package_with(id, scope, files, imports, &[])
    }

    /// [`Runtime::compile_package`] with host values injected as extra conjuncts
    /// ([`Injection`]: `@embed` and `@tag` values, positioned in their own files).
    pub fn compile_package_with(
        &mut self,
        id: PkgId,
        scope: &str,
        files: &[SourceFile<'_>],
        imports: &dyn Fn(&str) -> Option<PkgId>,
        injections: &[Injection<'_>],
    ) -> Vec<CompileError> {
        let mut outer = crate::hash::FxMap::default();
        let entry = self.eng.pkgs.get(id.0 as usize);
        let mut env = entry.and_then(|p| p.outer);
        let mut distance = 1;
        while let Some(id) = env {
            let frame = self.eng.store.env(id);
            for &a in &self.eng.store.v(frame.vertex).arcs {
                outer.entry(self.eng.store.v(a).label).or_insert(distance);
            }
            env = frame.up;
            distance += 1;
        }
        let inferred = self.infer_imports(files, entry.is_some_and(|p| p.infer_builtins));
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
            c.injections = injections;
            c.outer = outer;
            c.inferred = inferred;
            let exprs = c.compile_files(files);
            (exprs, c.errors)
        };
        if let Some(p) = self.eng.pkgs.get_mut(id.0 as usize) {
            p.files.extend(exprs);
            scope.clone_into(&mut p.scope);
        }
        errors
    }

    /// Compiles package `id` in the scope of `outer` and unifies `outer` into its value
    /// (Go's `Instance.Build`): identifiers its files do not declare may refer to the
    /// fields of `outer`. Call before compiling the package.
    pub fn set_package_scope(&mut self, id: PkgId, outer: VertexId) {
        if let Some(entry) = self.eng.pkgs.get_mut(id.0 as usize) {
            entry.values.push(outer);
            self.set_package_context(id, &[outer], false);
        }
    }

    /// Bind enclosing scopes from root to leaf, without unifying their fields.
    pub fn set_package_context(&mut self, id: PkgId, scopes: &[VertexId], infer_builtins: bool) {
        if id.0 as usize >= self.eng.pkgs.len() {
            return;
        }
        let outer = self.scope_env(scopes);
        let entry = &mut self.eng.pkgs[id.0 as usize];
        entry.outer = outer;
        entry.infer_builtins = infer_builtins;
    }

    fn scope_env(&mut self, scopes: &[VertexId]) -> Option<crate::store::EnvId> {
        let mut up = None;
        for &v in scopes {
            let w = self.resolved(v);
            up = Some(self.eng.new_env(up, w));
        }
        up
    }

    fn infer_imports(
        &mut self,
        files: &[SourceFile<'_>],
        enabled: bool,
    ) -> crate::hash::FxMap<String, PkgId> {
        let mut inferred = crate::hash::FxMap::default();
        if enabled {
            let registry = self.eng.registry.clone();
            for name in files.iter().flat_map(|f| f.ast.identifier_expressions()) {
                if !inferred.contains_key(name)
                    && let Some(path) = registry.builtin_path(name)
                    && let Some(id) = self.builtin_package(path)
                {
                    inferred.insert(name.to_owned(), id);
                }
            }
        }
        inferred
    }

    /// The unification of the regular fields of `values` (Go's `cue.Merge`, which unifies
    /// `Vertex.ToDataAll` of each).
    pub fn merge(&mut self, values: &[VertexId]) -> VertexId {
        let x = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        let env = self.eng.root_env();
        for &v in values {
            let d = self.eng.data_all(v);
            self.eng.store.vm(x).conjuncts.push(crate::store::Conjunct {
                expr: crate::store::ConjExpr::value(d),
                env,
                close: crate::store::CloseCtx::default(),
            });
        }
        x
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
        let scope = self.package_scope(self.root_of(v));
        let mut cur = v;
        for name in path {
            let l = Label::ident(&mut self.eng.int, name, &scope);
            cur = self.eng.lookup_arc(cur, l, Pos::NONE, None).ok()?;
        }
        Some(cur)
    }

    /// Formats a label path as CUE does in messages (`a.b."c-d"`).
    pub fn path_string(&self, path: &[Label]) -> String {
        self.eng.path_string(path)
    }

    /// [`Runtime::compile_expr`] as `cue -e` evaluates it (Go's `BuildExpr` on a built
    /// instance): the package `scope` belongs to is finalized first, so a value whose field
    /// failed is that error when the expression reads it (`x.a` of `x: {a: 1, _b: 1 & 2}`),
    /// while one read before it was finalized keeps what it read then.
    pub fn resolve_expr(
        &mut self,
        scope: VertexId,
        file: u32,
        expr: &str,
    ) -> (u32, Result<VertexId, Vec<CompileError>>) {
        self.compile_expr(scope, file, expr)
    }

    /// Compile one expression in the scope of a value. The source needs no prefix.
    pub fn compile_expr(
        &mut self,
        scope: VertexId,
        file: u32,
        expr: &str,
    ) -> (u32, Result<VertexId, Vec<CompileError>>) {
        let mut opts = ParseOptions::default();
        if !self.language_version.is_empty() {
            opts = opts.with_version(self.language_version.clone());
        }
        let parsed = parse_file_with(expr, FileId(file), &opts);
        let source = SourceFile {
            file,
            ast: &parsed.ast,
            src: expr,
        };
        let mut scopes = Vec::new();
        let mut current = Some(scope);
        while let Some(v) = current {
            scopes.push(v);
            current = self.parent(v);
        }
        scopes.reverse();
        (0, self.scoped_expression(&scopes, source, true))
    }

    /// Compile a parsed expression. Scopes are ordered from root to leaf.
    /// Only command expressions infer imports from unresolved names.
    pub fn scoped_expression(
        &mut self,
        scopes: &[VertexId],
        source: SourceFile<'_>,
        infer_imports: bool,
    ) -> Result<VertexId, Vec<CompileError>> {
        let [cuecue_syntax::Decl::Embed(expr)] = &source.ast[source.ast.file.decls] else {
            return Err(vec![CompileError {
                path: String::new(),
                prev: None,
                msg: "not an expression".into(),
                pos: Pos {
                    file: source.file,
                    offset: 0,
                },
            }]);
        };
        let pkg = scopes
            .first()
            .map_or_else(String::new, |&root| self.package_scope(root));
        self.build_expression(scopes, source, *expr, &pkg, infer_imports)
    }

    /// Compile one expression node in its original tree and source coordinates.
    /// The package path determines the identity of hidden labels.
    pub fn build_expression(
        &mut self,
        scopes: &[VertexId],
        source: SourceFile<'_>,
        expr: cuecue_syntax::ExprId,
        pkg: &str,
        infer_imports: bool,
    ) -> Result<VertexId, Vec<CompileError>> {
        if expr.0 as usize >= source.ast.expr_count() {
            return Err(vec![CompileError {
                path: String::new(),
                prev: None,
                msg: "expression is outside the syntax tree".into(),
                pos: Pos {
                    file: source.file,
                    offset: 0,
                },
            }]);
        }
        let registry = self.eng.registry.clone();
        let inferred = self.infer_imports(std::slice::from_ref(&source), infer_imports);
        if let Some(&root) = scopes.first() {
            self.eng.finalize(root);
        }
        let env = self
            .scope_env(scopes)
            .unwrap_or_else(|| self.eng.root_env());
        let e = {
            let mut c = Compiler::new(
                &mut self.eng.prog,
                &mut self.eng.int,
                &registry,
                pkg,
                &|_| None,
                source.ast,
            );
            c.legacy_embed = self.legacy_embed;
            c.inferred = inferred;
            for &v in scopes {
                let w = self.eng.store.deref(v);
                c.scope(
                    self.eng
                        .store
                        .v(w)
                        .arcs
                        .iter()
                        .map(|&a| self.eng.store.v(a).label),
                );
            }
            let e = c.expression(source, expr);
            if !c.errors.is_empty() {
                return Err(c.errors);
            }
            e
        };
        // Go's adt.Resolve retains the original arc of a shared field.
        if let Ok(Some(w)) = self.eng.resolve(e, env) {
            let raw = self.eng.raw_arc(e, env).filter(|&a| {
                self.eng.store.v(a).shared && self.eng.store.deref(a) == self.eng.store.deref(w)
            });
            return Ok(raw.unwrap_or_else(|| self.eng.store.deref(w)));
        }
        let x = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        self.eng.store.vm(x).conjuncts.push(crate::store::Conjunct {
            expr: crate::store::ConjExpr::Expr(e),
            env,
            close: crate::store::CloseCtx::default(),
        });
        Ok(x)
    }

    /// Evaluate a root and its regular fields without converting it to data.
    pub fn finalize(&mut self, root: VertexId) {
        self.eng.finalize(root);
    }

    /// Go CUE's `Value.Eval` resolves a reference and marks only its root as data.
    pub fn eval(&mut self, v: VertexId) -> VertexId {
        if self.is_zero(v) {
            return v;
        }
        self.eng.finalize(v);
        let w = self.eng.store.deref(v);
        let mut data = self.eng.store.v(w).clone();
        data.extra().evaluated_data = true;
        self.eng.store.push_vertex(data)
    }

    /// Whether [`Self::eval`] selected the evaluated data for this value.
    pub fn is_evaluated_data(&self, v: VertexId) -> bool {
        self.eng.store.v(v).evaluated_data()
    }

    fn operands(&mut self, v: VertexId) -> Vec<crate::store::Conjunct> {
        let x = self.eng.store.v(v);
        if !x.evaluated_data() {
            return x.conjuncts.clone();
        }
        vec![crate::store::Conjunct {
            expr: crate::store::ConjExpr::value(crate::value::Value::Vertex(v)),
            env: self.eng.root_env(),
            close: crate::store::CloseCtx::default(),
        }]
    }

    /// The zero value has no vertex in Go. A failed lookup still has one.
    pub fn is_zero(&self, v: VertexId) -> bool {
        self.eng.store.zero == Some(v)
    }

    /// Go's cue.Unify ignores zero values and repeats of the first vertex.
    /// When no other operand remains, keep that vertex and its identity.
    pub fn unify<'a>(&mut self, values: impl IntoIterator<Item = &'a VertexId>) -> VertexId {
        let zero = self.eng.store.zero;
        let mut values = values.into_iter().copied().filter(|&v| Some(v) != zero);
        let Some(first) = values.next() else {
            return self.eng.store.zero_value();
        };
        let mut rest = values.filter(|&v| v != first);
        let Some(second) = rest.next() else {
            return first;
        };
        let v = self.eng.store.v(self.declaration_vertex(first));
        let x = self.eng.store.new_vertex(v.label, v.parent);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        for u in [first, second].into_iter().chain(rest) {
            let cs = self.operands(u);
            self.eng.store.vm(x).conjuncts.extend(cs);
        }
        x
    }

    /// Go's Value.Unify.
    pub fn unify_at(&mut self, v: VertexId, w: VertexId) -> VertexId {
        self.unify(&[v, w])
    }

    /// Go's Value.UnifyAccept. Each operand forms an embedding. If an operand
    /// itself came from `UnifyAccept`, its inner definitions must still agree.
    ///
    /// # Panics
    /// If both operands are nonzero and `accept` is the zero value.
    pub fn unify_accept(&mut self, v: VertexId, w: VertexId, accept: VertexId) -> VertexId {
        self.unify_accept_with_origin(v, w, accept).0
    }

    /// Return the result and the operand whose path it inherits.
    /// A rejected field belongs to the accepting schema.
    ///
    /// # Panics
    /// If both operands exist and `accept` is the zero value.
    pub fn unify_accept_with_origin(
        &mut self,
        v: VertexId,
        w: VertexId,
        accept: VertexId,
    ) -> (VertexId, VertexId) {
        if self.is_zero(v) {
            return (w, w);
        }
        if self.is_zero(w) {
            return (v, v);
        }
        assert!(!self.is_zero(accept), "accept must exist");
        let x = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        let scopes = self.eng.groups.open_pair();
        for (u, scope) in [v, w].into_iter().zip(scopes) {
            let mut cs = self.operands(u);
            for c in &mut cs {
                if self.eng.groups.is_embedding(c.close.group) {
                    c.close.group = self.eng.groups.nest(c.close.group, scope);
                } else if self.eng.store.v(u).label.is_def() {
                    c.close.group = scope;
                }
            }
            self.eng.store.vm(x).conjuncts.extend(cs);
        }
        self.eng.finalize(x);
        self.place_result(v, x);
        if self.eng.finalized_fault(x).is_none() {
            self.eng.expand(accept);
            if !Engine::fixed_length_list(self.eng.store.v(accept))
                && self.eng.is_open_struct(accept)
            {
                return (x, v);
            }
            for a in self.eng.store.v(x).arcs.clone() {
                let label = self.eng.store.v(a).label;
                if !self.eng.accepts(accept, label) {
                    let msg = format!("field not allowed: {}", label.selector(&self.eng.int));
                    let error = self
                        .eng
                        .value_vertex(crate::value::Value::bottom(crate::Bottom::eval(msg)));
                    return (self.place_result(accept, error), accept);
                }
            }
        }
        (x, v)
    }

    /// The declaration attributes (`{x, @name(...)}`) of the struct literals unified into
    /// `v`, with where each is written, without repeats of the same text (Go's
    /// `export.ExtractDeclAttrs` over `Vertex.Structs`).
    pub fn decl_attributes(&mut self, v: VertexId) -> Vec<(crate::Attr, Pos)> {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        let structs: Vec<_> = self
            .eng
            .store
            .v(w)
            .extra
            .as_ref()
            .map_or_else(Vec::new, |x| x.structs.iter().map(|s| s.sid).collect());
        let mut out: Vec<(crate::Attr, Pos)> = Vec::new();
        for sid in structs {
            let pos = self.eng.prog.struct_attr_pos.get(&sid);
            for (i, (_, n, b)) in self.eng.prog.struct_attrs(sid).iter().enumerate() {
                if out.iter().any(|(a, _)| *a.name == **n && *a.body == **b) {
                    continue;
                }
                let p = pos.and_then(|p| p.get(i)).copied().unwrap_or(Pos::NONE);
                out.push((
                    crate::Attr {
                        name: n.to_string(),
                        body: b.to_string(),
                    },
                    p,
                ));
            }
        }
        out
    }

    /// The field attributes of field `v` from all its declarations, with where each is
    /// written, without repeats of the same text (Go's `export.extractFieldAttrs`).
    pub fn field_attributes(&self, v: VertexId) -> Vec<(crate::Attr, Pos)> {
        let mut out: Vec<(crate::Attr, Pos)> = Vec::new();
        for c in &self.eng.store.v(v).conjuncts {
            let crate::store::ConjExpr::Expr(e) = c.expr else {
                continue;
            };
            let Some(m) = self.eng.prog.meta.get(&e) else {
                continue;
            };
            for (i, (n, b)) in m.attrs.iter().enumerate() {
                if out.iter().any(|(a, _)| *a.name == **n && *a.body == **b) {
                    continue;
                }
                out.push((
                    crate::Attr {
                        name: n.to_string(),
                        body: b.to_string(),
                    },
                    m.attr_pos.get(i).copied().unwrap_or(Pos::NONE),
                ));
            }
        }
        out
    }

    /// `v` as Go's `OpContext.Str` writes values in messages (`[{x:5}]`).
    pub fn message_str(&mut self, v: VertexId) -> String {
        self.eng.fmt_value(&crate::value::Value::Vertex(v))
    }

    /// Where field `v` is declared: the label of its first conjunct written as a field.
    pub fn label_position(&self, v: VertexId) -> Option<Pos> {
        self.eng
            .store
            .v(self.declaration_vertex(v))
            .conjuncts
            .iter()
            .find_map(|c| match c.expr {
                crate::store::ConjExpr::Expr(e) => Some(self.eng.prog.label_pos(e)),
                crate::store::ConjExpr::Value(..) => None,
            })
    }

    /// Where `v` is written: the position of its first conjunct (Go's `Value.Pos`).
    pub fn position(&self, v: VertexId) -> Option<Pos> {
        self.eng
            .store
            .v(v)
            .conjuncts
            .iter()
            .find_map(|c| match c.expr {
                crate::store::ConjExpr::Expr(e) => Some(self.eng.prog.pos(e)),
                crate::store::ConjExpr::Value(_, pos) => (!pos.is_none()).then_some(pos),
            })
    }

    /// A failed guard or a finalized child can leave other fields available for export.
    pub fn propagated_child_error(&self, v: VertexId) -> bool {
        let x = self.eng.store.v(self.eng.store.deref(v));
        x.err.as_ref().is_some_and(|b| b.child_error) || self.eng.finalized_fault(v).is_some()
    }

    /// The error `v` itself evaluated to, if any: its message and whether it is incomplete.
    pub fn own_error(&mut self, v: VertexId) -> Option<(String, bool)> {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        let mut e = self.eng.store.v(w).err.clone()?;
        self.eng.render_error(&mut e);
        Some((e.msg.clone(), e.is_incomplete()))
    }

    /// The positions of the conjuncts that determined `v`'s value, as Go reports them for
    /// an error about the value (`non-concrete value string`).
    pub fn value_positions(&mut self, v: VertexId) -> Vec<Pos> {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        self.eng.store.v(w).pos.clone()
    }

    /// The positions Go reports for a value named in an error: those of a list or
    /// struct's conjuncts and of its scalar.
    pub fn node_positions(&mut self, v: VertexId) -> Vec<Pos> {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        self.eng.node_positions(w)
    }

    /// Where the bounds and validators constraining `v` were written, in order.
    pub fn constraint_positions(&mut self, v: VertexId) -> Vec<Pos> {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        let x = self.eng.store.v(w);
        x.constraints().iter().map(|&(_, p)| p).collect()
    }

    /// Go's `Value.Path().String()`: the labels from the package root to `v` (`a.#B[0]."c-d"`).
    pub fn path_of(&self, v: VertexId) -> String {
        self.format_path(&self.eng.path_of(v))
    }

    /// Format a selector path with bracketed list indices.
    ///
    /// # Panics
    /// Panics if a vertex label resolves to a pattern without a filter.
    /// No vertex label can represent such a pattern.
    pub fn format_path(&self, labels: &[Label]) -> String {
        crate::Selector::format_selectors(labels.iter().map(|&l| self.path_selector(l)))
            .expect("vertex labels never contain pattern selectors")
    }

    /// The root `v` is part of: the package or file value whose path [`Runtime::path_of`]
    /// gives (Go's `ReferencePath` root for references within it).
    pub fn root_of(&self, v: VertexId) -> VertexId {
        let mut cur = v;
        while let Some(p) = self.eng.store.v(cur).parent {
            cur = p;
        }
        cur
    }

    /// Go's `cue.Dereference`: the value `v` refers to when its single conjunct is a
    /// reference, else `v`. A failed resolution returns an error at the original path.
    pub fn dereference(&mut self, v: VertexId) -> Option<VertexId> {
        let cs = self.eng.store.v(v).conjuncts.clone();
        let [c] = cs.as_slice() else {
            return Some(v);
        };
        let crate::store::ConjExpr::Expr(e) = c.expr else {
            return Some(v);
        };
        match self.eng.resolve(e, c.env) {
            Ok(Some(w)) => {
                self.eng.finalize(w);
                Some(w)
            }
            Ok(None) => Some(v),
            Err(b) => {
                // Go newErrValue keeps the original path, and the bottom as
                // a conjunct so that another unification sees the same error.
                let node = self.eng.value_vertex(crate::value::Value::Bottom(b));
                self.place_result(v, node);
                self.eng.finalize(node);
                Some(node)
            }
        }
    }

    /// Go's `Value.Template` only exposes a lookup function for structs
    /// with pattern constraints. That function uses an optional selector.
    pub fn template_field(&mut self, v: VertexId, label: &str) -> Option<VertexId> {
        let w = self.resolved(v);
        if self.eng.store.v(w).patterns().is_empty() {
            return None;
        }
        self.select(w, crate::Selector::Optional(label))
    }

    /// Source records attached by the host, including during builtin calls.
    pub fn host_sources<T: 'static>(&self) -> Option<&T> {
        self.eng.host_sources.as_ref()?.downcast_ref()
    }

    /// Access the host's source table. Cloned runtimes share it until a write.
    ///
    /// # Panics
    /// If the host changes the source table type in an existing runtime.
    pub fn host_sources_mut<T: Default + Clone + Send + Sync + 'static>(&mut self) -> &mut T {
        let table = self
            .eng
            .host_sources
            .get_or_insert_with(|| Arc::new(T::default()));
        if Arc::get_mut(table).is_none() {
            *table = Arc::new(
                table
                    .downcast_ref::<T>()
                    .expect("source table type")
                    .clone(),
            );
        }
        Arc::get_mut(table)
            .and_then(|s| s.downcast_mut())
            .expect("source table type")
    }

    /// Register the name used to order source positions in diagnostics.
    pub fn set_file_name(&mut self, file: u32, name: String) {
        self.eng.file_names.insert(file, name);
    }

    /// The import path and source of a builtin package's file, for positions in it
    /// (see [`Package::cue_source`](crate::builtin::Package::cue_source)).
    pub fn builtin_source(&self, file: u32) -> Option<(&str, &str)> {
        let idx = u32::MAX.checked_sub(file)?.checked_sub(1)?;
        self.eng.registry.package_source(idx as usize)
    }

    /// The name and text of a source a builtin decoded values from (see
    /// [`Call::source_file`](crate::builtin::Call::source_file)), for positions in it.
    pub fn decoded_source(&self, file: u32) -> Option<(&str, &str)> {
        let i = file.checked_sub(crate::engine::DECODED_FILES)?;
        self.eng
            .decoded
            .get(i as usize)
            .map(|(n, s)| (n.as_str(), &**s))
    }

    /// The parent of field `v` (Go's `Vertex.Parent`).
    pub fn parent(&self, v: VertexId) -> Option<VertexId> {
        self.eng.store.v(v).parent
    }

    /// The fields and elements of `v` as evaluated, without following structure sharing
    /// (Go's `Vertex.Arcs`).
    pub fn arcs(&self, v: VertexId) -> Vec<VertexId> {
        self.eng.store.v(v).arcs.clone()
    }

    /// The fields of the evaluated value of `v` as Go's `Vertex.Arcs` holds them: a value
    /// cuecue shares within the field itself (at the same path) counts as the field's own,
    /// while a field sharing another one's value through a reference has none of its own,
    /// as in Go's structure sharing.
    pub fn value_arcs(&mut self, v: VertexId) -> Vec<VertexId> {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        if w != v && self.eng.path_of(w) == self.eng.path_of(v) {
            self.eng.expand(w);
            return self.eng.store.v(w).arcs.clone();
        }
        self.eng.store.v(v).arcs.clone()
    }

    /// The label of field `v`.
    pub fn label(&self, v: VertexId) -> Label {
        self.eng.store.v(v).label
    }

    /// The labels from the root to `v`.
    pub fn path_labels(&self, v: VertexId) -> Vec<Label> {
        self.eng.path_of(v)
    }

    /// Recover the selector without quoting field names or losing hidden scopes.
    pub fn path_selector(&self, label: Label) -> crate::Selector<'_> {
        label.path_selector(&self.eng.int)
    }

    /// Start a new configuration's display numbering after its cached imports.
    /// The arena identities of existing let bindings never change.
    pub fn begin_configuration(&mut self, imported_lets: u32) {
        self.eng.prog.let_serial = imported_lets;
    }

    /// Number of let declarations compiled in this configuration so far.
    pub fn let_count(&self) -> u32 {
        self.eng.prog.let_serial
    }

    /// Intern an identifier, including the package scope of hidden fields.
    pub fn ident_label(&mut self, name: &str, package: &str) -> Label {
        Label::ident(&mut self.eng.int, name, package)
    }

    /// The label of a string field name (`"a-b"`, `$id`).
    pub fn string_label(&mut self, name: &str) -> Label {
        Label::string(&mut self.eng.int, name)
    }

    /// The name of a label without quotes or package scope (`a-b`, `_h`, `3`).
    pub fn label_name(&self, l: Label) -> String {
        l.name(&self.eng.int)
    }

    /// A label as written in CUE source (`a`, `"a-b"`, `#A`, `_h`, `3`).
    pub fn label_selector(&self, l: Label) -> String {
        l.selector(&self.eng.int)
    }

    /// The package registered for this exact root and, for builtins, its import path.
    /// Do not create roots for imports that have not yet been evaluated.
    pub fn root_package(&self, v: VertexId) -> Option<(PkgId, Option<&str>)> {
        let i = self.eng.pkgs.iter().position(|p| p.root == Some(v))?;
        let p = &self.eng.pkgs[i];
        Some((
            PkgId(u32::try_from(i).ok()?),
            p.builtin.map(|_| p.path.as_str()),
        ))
    }

    /// The scope of hidden labels in the package whose root is `v` (`""` if `v` is not a
    /// package root).
    pub fn package_scope(&self, v: VertexId) -> String {
        self.eng
            .pkgs
            .iter()
            .find(|p| p.root == Some(v))
            .map_or_else(String::new, |p| p.scope.clone())
    }

    /// Field `l` of `v` if it exists as a regular, hidden or definition field (or element).
    pub fn lookup_label(&mut self, v: VertexId, l: Label) -> Option<VertexId> {
        let w = self.eng.lookup(v, l, Pos::NONE, None).ok()?;
        self.eng.expand(w);
        (self.eng.store.v(w).arc_type == crate::ir::ArcType::Member).then_some(w)
    }

    /// Go's `Vertex.IsConcrete` for a value whose kind is neither struct nor list: a
    /// concrete scalar or an error.
    pub fn is_concrete_scalar(&mut self, v: VertexId) -> bool {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        let x = self.eng.store.v(w);
        if x.err.is_some() {
            return true;
        }
        x.scalar.is_some() && !matches!(x.scalar, Some(crate::value::Value::Vertex(_)))
    }

    /// Whether a value exists, including existing fields with evaluation errors.
    pub fn exists(&mut self, v: VertexId) -> bool {
        !self.is_zero(v) && !self.bottom(v).is_some_and(|b| b.not_exists)
    }

    /// The error `v` evaluated to, if any (Go's `BaseValue` bottom of the finalized value):
    /// its own error, or the first fatal error of a field (`AddChildError`).
    pub fn bottom(&mut self, v: VertexId) -> Option<std::sync::Arc<crate::Bottom>> {
        self.child_error(v).map(|(_, b)| b)
    }

    /// Go's `Value.Err`: [`Runtime::bottom`] with the vertex the error arose in.
    pub fn child_error(
        &mut self,
        v: VertexId,
    ) -> Option<(VertexId, std::sync::Arc<crate::Bottom>)> {
        if self.is_zero(v) {
            let mut err = crate::Bottom::incomplete("undefined value");
            err.not_exists = true;
            return Some((v, Arc::new(err)));
        }
        self.eng.finalize(v);
        if let Some((origin, mut err)) = self.eng.fault(v) {
            self.eng.render_error(&mut err);
            return Some((origin, err));
        }
        let w = self.eng.store.deref(v);
        self.eng.check_finalized_size(w).err().map(|err| (v, err))
    }

    /// `v` as CUE prints it in messages (`"a"`, `int`, `{a: 1}`).
    pub fn format(&mut self, v: VertexId) -> String {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        let val = self.eng.value_of(w);
        self.eng.fmt_value(&val)
    }

    /// Where each conjunct of field `v` is declared: its label, or the expression for a
    /// conjunct that is not a field (Go's `Conjunct.Source().Pos()`).
    pub fn conjunct_positions(&self, v: VertexId) -> Vec<Pos> {
        self.eng
            .store
            .v(v)
            .conjuncts
            .iter()
            .map(|c| match c.expr {
                crate::store::ConjExpr::Expr(e) => self.eng.prog.label_pos(e),
                crate::store::ConjExpr::Value(_, pos) => pos,
            })
            .filter(|p| !p.is_none())
            .collect()
    }

    /// The engine, for crates that build on the evaluator.
    pub fn engine(&mut self) -> &mut Engine {
        &mut self.eng
    }
}

/// The file id of the source of builtin package `idx` (counting down from `u32::MAX - 1`;
/// `u32::MAX` is no file).
fn builtin_file(idx: usize) -> u32 {
    u32::MAX - 1 - u32::try_from(idx).unwrap_or(0)
}
