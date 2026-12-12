//! The public entry point: register packages, compile them, evaluate and export.

mod host;

use std::fmt::Write as _;
use std::sync::Arc;

use cuecue_syntax::{Ast, FileId, ParseOptions, parse_file, parse_file_with};

use crate::builtin::Registry;
use crate::compile::{CompileError, Compiler, Injection, SourceFile};
use crate::engine::{Engine, PkgEntry};
use crate::export::ExportError;
use crate::ir::{PkgId, Pos};
use crate::label::Label;
use crate::store::VertexId;

pub use host::HostExpr;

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
        Runtime {
            eng: Engine::new(Arc::new(registry)),
            legacy_embed: false,
            language_version: String::new(),
        }
    }

    /// Sets host budgets for evaluations from now on. None are set by default, as Go has
    /// none; a host evaluating untrusted input opts in.
    pub fn set_limits(&mut self, limits: crate::Limits) {
        self.eng.limits = limits;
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
            outer: None,
            values: Vec::new(),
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
        let mut outer = crate::hash::FxSet::default();
        if let Some(o) = self.eng.pkgs.get(id.0 as usize).and_then(|p| p.outer) {
            self.eng.expand(o);
            let o = self.eng.store.deref(o);
            outer = self
                .eng
                .store
                .v(o)
                .arcs
                .iter()
                .map(|&a| self.eng.store.v(a).label)
                .collect();
        }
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
        if let Some(p) = self.eng.pkgs.get_mut(id.0 as usize) {
            p.outer = Some(outer);
            p.values.push(outer);
        }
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
        let mut root = scope;
        while let Some(p) = self.eng.store.v(root).parent {
            root = p;
        }
        self.eng.finalize(root);
        self.compile_expr(scope, file, expr)
    }

    /// Compiles expression `expr` in the scope of `scope` (a package value or a struct of it):
    /// its identifiers refer to `scope`'s fields, and names such as `strings` that nothing
    /// declares to standard library packages (Go's `cue.InferBuiltins`). Positions are in
    /// `file`, at offsets that start `prefix` bytes before the expression: the result is
    /// `prefix` and the value. `expr` must parse as a single expression.
    pub fn compile_expr(
        &mut self,
        scope: VertexId,
        file: u32,
        expr: &str,
    ) -> (u32, Result<VertexId, Vec<CompileError>>) {
        let mut root = scope;
        while let Some(p) = self.eng.store.v(root).parent {
            root = p;
        }
        let pkg = self
            .eng
            .pkgs
            .iter()
            .find(|p| p.root == Some(root))
            .map_or_else(String::new, |p| p.scope.clone());
        self.eng.expand(scope);
        let scope = self.eng.store.deref(scope);
        let names: Vec<String> = self
            .eng
            .store
            .v(scope)
            .arcs
            .clone()
            .into_iter()
            .map(|a| self.eng.store.v(a).label.name(&self.eng.int))
            .filter(|n| {
                let b = n.strip_prefix('_').unwrap_or(n);
                let b = b.strip_prefix('#').unwrap_or(b);
                !b.is_empty() && crate::label::is_identifier(b)
            })
            .collect();
        // The scope's names are declared in the synthetic file, so references to them resolve
        // like references to top-level fields; the expression is its last (embedded)
        // declaration.
        let mut src = String::new();
        for n in &names {
            src.push_str(n);
            src.push_str(": _\n");
        }
        let prefix = u32::try_from(src.len()).unwrap_or(u32::MAX);
        src.push_str(expr);
        src.push('\n');
        // Go parses expressions at the module's language version, like its files.
        let mut opts = ParseOptions::default();
        if !self.language_version.is_empty() {
            opts = opts.with_version(self.language_version.clone());
        }
        let parsed = parse_file_with(&src, FileId(file), &opts);
        let files = [SourceFile {
            file,
            ast: &parsed.ast,
            src: &src,
        }];
        let registry = self.eng.registry.clone();
        let empty = Ast::default();
        // A lexical binding always wins. The compiler consults this table only
        // for unresolved identifiers, immediately before predeclared names.
        let mut inferred = crate::hash::FxMap::default();
        for name in parsed.ast.identifier_expressions() {
            if !inferred.contains_key(name)
                && let Some(path) = registry.builtin_path(name)
                && let Some(id) = self.builtin_package(path)
            {
                inferred.insert(name.to_owned(), id);
            }
        }
        let (exprs, errors) = {
            let mut c = Compiler::new(
                &mut self.eng.prog,
                &mut self.eng.int,
                &registry,
                &pkg,
                &|_| None,
                &empty,
            );
            c.legacy_embed = self.legacy_embed;
            c.inferred = inferred;
            c.anon_file_scope = true;
            let exprs = c.compile_files(&files);
            (exprs, c.errors)
        };
        if !errors.is_empty() {
            return (prefix, Err(errors));
        }
        let embed = exprs.first().and_then(|&e| match self.eng.prog.ir(e) {
            crate::ir::Ir::Struct(sid) => {
                self.eng
                    .prog
                    .strukt(*sid)
                    .decls
                    .iter()
                    .rev()
                    .find_map(|d| match d {
                        crate::ir::Decl::Embed(x) => Some(*x),
                        _ => None,
                    })
            }
            _ => None,
        });
        let Some(e) = embed else {
            return (
                prefix,
                Err(vec![CompileError {
                    path: String::new(),
                    prev: None,
                    msg: "not an expression".into(),
                    pos: Pos {
                        file,
                        offset: prefix,
                    },
                }]),
            );
        };
        let env = self.eng.store.new_env(crate::store::Env {
            up: None,
            vertex: scope,
            label: None,
        });
        // Go's `BuildExpr` (`adt.Resolve`): a reference is the vertex it resolves to.
        if let Ok(Some(w)) = self.eng.resolve(e, env) {
            // The arc itself (`LookupRaw`): a field sharing another value is reported at its
            // own path.
            let raw = self.eng.raw_arc(e, env).filter(|&a| {
                self.eng.store.v(a).shared && self.eng.store.deref(a) == self.eng.store.deref(w)
            });
            return (prefix, Ok(raw.unwrap_or_else(|| self.eng.store.deref(w))));
        }
        let x = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        self.eng.store.vm(x).conjuncts.push(crate::store::Conjunct {
            expr: crate::store::ConjExpr::Expr(e),
            env,
            close: crate::store::CloseCtx::default(),
        });
        (prefix, Ok(x))
    }

    /// A new value: the unification of `values` (like `a & b`, conjuncts are shared).
    pub fn unify(&mut self, values: &[VertexId]) -> VertexId {
        let x = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        for &v in values {
            let cs = self.eng.store.v(v).conjuncts.clone();
            self.eng.store.vm(x).conjuncts.extend(cs);
        }
        x
    }

    /// `v` unified with `w`, at the place of `v`: its parent and label, so errors carry
    /// its path (Go's `Value.Unify`).
    pub fn unify_at(&mut self, v: VertexId, w: VertexId) -> VertexId {
        let (label, parent) = {
            let x = self.eng.store.v(v);
            (x.label, x.parent)
        };
        let x = self.eng.store.new_vertex(label, parent);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        for u in [v, w] {
            let cs = self.eng.store.v(u).conjuncts.clone();
            self.eng.store.vm(x).conjuncts.extend(cs);
        }
        x
    }

    /// Go's Value.UnifyAccept. Each operand forms an embedding. If an operand
    /// itself came from `UnifyAccept`, its inner definitions must still agree.
    pub fn unify_accept(&mut self, v: VertexId, w: VertexId, accept: VertexId) -> VertexId {
        let x = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(x).arc_type = crate::ir::ArcType::Member;
        let scopes = self.eng.groups.open_pair();
        for (u, scope) in [v, w].into_iter().zip(scopes) {
            let mut cs = self.eng.store.v(u).conjuncts.clone();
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
        self.eng.store.vm(x).label = self.eng.store.v(v).label;
        self.eng.store.set_parent(x, self.eng.store.v(v).parent);
        if self.eng.finalized_fault(x).is_none() {
            self.eng.expand(accept);
            for a in self.eng.store.v(x).arcs.clone() {
                let label = self.eng.store.v(a).label;
                if !self.eng.accepts(accept, label) {
                    let msg = format!("field not allowed: {}", label.selector(&self.eng.int));
                    self.eng
                        .add_err(x, Arc::new(crate::error::Bottom::eval(msg)));
                    break;
                }
            }
        }
        x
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
            .v(v)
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
        let mut out = String::new();
        for l in self.eng.path_of(v) {
            if let Some(i) = l.as_index() {
                let _ = write!(out, "[{i}]");
                continue;
            }
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(&l.selector(&self.eng.int));
        }
        out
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
                self.eng.store.vm(node).label = self.eng.store.v(v).label;
                self.eng.store.set_parent(node, self.eng.store.v(v).parent);
                self.eng.finalize(node);
                Some(node)
            }
        }
    }

    /// Go's `Value.LookupPath(MakePath(Str(label).Optional()))` on struct `v`, as
    /// `Value.Template` uses it: the field `label` of any arc type, else a value of the
    /// pattern constraints of `v` that match `label`. `None` if `v` has no pattern
    /// constraints or none of them match.
    pub fn template_field(&mut self, v: VertexId, label: &str) -> Option<VertexId> {
        self.eng.expand(v);
        let w = self.eng.store.deref(v);
        let n = self.eng.store.v(w).patterns().len();
        if n == 0 {
            return None;
        }
        let l = Label::string(&mut self.eng.int, label);
        for a in self.eng.field_order(w) {
            let x = self.eng.store.v(a);
            if x.label == l && x.arc_type != crate::ir::ArcType::NotPresent {
                return Some(a);
            }
        }
        let mut conj = Vec::new();
        for i in 0..n {
            if self.eng.pattern_matches(w, i, l) {
                let p = self.eng.store.v(w).patterns()[i].clone();
                let env = self.eng.store.new_env(crate::store::Env {
                    label: Some(l),
                    ..*self.eng.store.env(p.env)
                });
                let close = self.eng.child_ctx(p.close, l, u32::MAX);
                conj.push(crate::store::Conjunct {
                    expr: crate::store::ConjExpr::Expr(p.value),
                    env,
                    close,
                });
            }
        }
        if conj.is_empty() {
            return None;
        }
        let x = self.eng.store.new_vertex(l, Some(w));
        let vx = self.eng.store.vm(x);
        vx.arc_type = crate::ir::ArcType::Member;
        // Not an arc of `w`: a value of its own, as Go's lookup makes it.
        vx.is_disjunct = true;
        vx.conjuncts = conj;
        Some(x)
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
        self.eng.finalize(v);
        let (origin, mut err) = self.eng.fault(v)?;
        self.eng.render_error(&mut err);
        Some((origin, err))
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
