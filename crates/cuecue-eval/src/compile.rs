//! The compiler: syntax trees to IR with resolved references.
//!
//! Identifiers are resolved lexically while compiling, using a stack of scope [`Frame`]s. Struct
//! and list literals and `for`/`let` comprehension clauses open a runtime scope (`up` 1); field
//! frames for pattern aliases do not (`up` 0). A reference compiles to "walk `up` environments,
//! then look up this label", so evaluation never searches by name.
//!
//! Identifiers not bound in any enclosing literal resolve, in order, to: top-level fields of any
//! file of the package, imports of the file, predeclared identifiers (`int`, `len`, ...).
//! Errors (unresolved references, unused `let`s, invalid labels) are collected with the field
//! path where they occur; `cue` reports them before evaluating.

mod decl;
mod expr;
mod func;
pub(crate) use expr::{builtin_range_decl, builtin_range_name, builtin_range_source};

use std::sync::Arc;

use cuecue_syntax::{Ast, ExprId as AstExpr, Span};

use crate::builtin::Registry;
use crate::hash::{FxMap, FxSet};
use crate::ir::{ExprId, Ir, LetId, PkgId, Pos, Program};
use crate::label::{Interner, Label, Sym};

/// One parsed file of a package.
#[derive(Clone, Copy, Debug)]
pub struct SourceFile<'a> {
    /// Index used in [`Pos::file`].
    pub file: u32,
    pub ast: &'a Ast,
    pub src: &'a str,
}

/// A value injected by the host into a package as an extra conjunct (`@embed`, `@tag`): the
/// expression `expr` of `ast` (positions in file `ast_file`) is unified with the value of the
/// field whose value starts at offset `at` of file `file`, or, with `decl`, embedded in the
/// struct at the declaration attribute starting at `at`.
#[derive(Clone, Copy, Debug)]
pub struct Injection<'a> {
    pub file: u32,
    pub at: u32,
    pub decl: bool,
    pub ast_file: u32,
    pub ast: &'a Ast,
    pub src: &'a str,
    pub expr: cuecue_syntax::ExprId,
}

/// A compile error: message, field path and position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    pub path: String,
    pub msg: String,
    pub pos: Pos,
    /// A position the message names (Go's `previous declaration at …`), which the host
    /// appends to the message.
    pub prev: Option<Pos>,
}

/// What an identifier is bound to.
#[derive(Clone, Copy, Debug)]
enum Binding {
    /// A field of the struct this frame belongs to.
    Field(Label),
    Let(LetId),
    /// A comprehension variable, stored as an arc of the clause environment.
    Var(Label),
    /// The label of the field a pattern applies to.
    LabelAlias,
    /// The value of the field a pattern applies to.
    ValueAlias,
    /// The postfix field alias of a pattern or dynamic field (`[p]~(K,V)`, `(k)~V`): the
    /// field's value, as Go's `DynamicReference`.
    FieldAlias,
    /// An old-style value alias of field `f: X=v` (Go's `ValueReference`): the vertex `v` is
    /// evaluated in, as `f` of the instance being evaluated, not of where `v` is written.
    FieldValue(Label),
    /// The label of a regular field, as a string (`a~(K,V)`'s `K`).
    LabelString(Label),
    /// Resolved package, import path, and whether the name differs from the default.
    Import(PkgId, Sym, bool),
    /// An import of a builtin package that does not exist (reported where it is imported):
    /// the bottom its references evaluate to.
    UndefinedBuiltin(ExprId),
    /// An external import without a supplied instance. Each use reports its own path.
    MissingImport(Sym),
    /// The value of a field with a dynamic or interpolated label (`(k)~X`): the field's
    /// label expression, evaluated in the field's scope ([`Ir::Outer`]).
    Dynamic(AstExpr),
    /// The label of such a field (`(k)~(K,V)`'s `K`).
    DynamicLabel,
    /// A function parameter, seen from a parameter constraint, default or result, where
    /// referring to it is reserved.
    ReservedParam,
}

#[derive(Debug, Default)]
struct Frame {
    up: u32,
    names: FxMap<Box<str>, Binding>,
    /// Lets declared in this frame and whether they were used: (name, pos, used).
    lets: Vec<(Box<str>, Pos, LetId)>,
    /// Field aliases (`a~X`, `X=a`) declared in this frame: (name, pos, used). Go's
    /// `insertAlias` entries, reported when unused as lets are.
    aliases: Vec<(Box<str>, Pos, bool)>,
    /// Aliases bound in this frame that another frame declares: (frame, index in its
    /// `aliases`). The value of a dynamic field binds its field's aliases anew.
    alias_ref: FxMap<Box<str>, (usize, usize)>,
    /// References to the lets of this frame, in compile order.
    let_refs: Vec<LetRefSite>,
    /// Imports of a file frame: (name, description for messages, position).
    imports: Vec<(Box<str>, String, Pos)>,
}

/// A reference to a let, for Go's cycle check of lets compiled on lookup.
#[derive(Debug)]
struct LetRefSite {
    target: LetId,
    /// The let of the same frame whose expression holds the reference.
    owner: Option<LetId>,
    pos: Pos,
    /// The compile path at the reference (Go's `c.path()`).
    path: String,
}

/// Compiles the files of one package.
pub(crate) struct Compiler<'a> {
    pub(crate) prog: &'a mut Program,
    pub(crate) int: &'a mut Interner,
    pub(crate) registry: &'a Registry,
    /// Scope for hidden labels.
    pub(crate) pkg: &'a str,
    pub(crate) imports: &'a dyn Fn(&str) -> Option<PkgId>,
    pub(crate) errors: Vec<CompileError>,
    /// Compile for a language version before v0.18 (see `StructLit::legacy_embed`).
    pub(crate) legacy_embed: bool,
    /// The file being compiled has `@experiment(functions)`.
    pub(crate) functions: bool,
    try_owner: Option<Pos>,
    /// Go's `compile.Config.Imports` for unresolved names.
    pub(crate) inferred: FxMap<String, PkgId>,
    /// Distance to the nearest enclosing binding, beyond the package.
    pub(crate) outer: FxMap<Label, u32>,
    frames: Vec<Frame>,
    /// Top-level identifier labels of all files.
    file_scope: FxSet<Box<str>>,
    /// The field path being compiled, for messages.
    path: Vec<String>,
    used_lets: FxSet<LetId>,
    /// The lets whose expressions are being compiled, with the index of their frame.
    let_stack: Vec<(usize, LetId)>,
    used_imports: FxSet<Box<str>>,
    /// Dynamic label expressions being compiled: (frame index, label start). Like Go's label
    /// pass, a label expression may only use dynamic aliases of earlier fields.
    keys: Vec<(usize, u32)>,
    /// Compiled label expressions of dynamic fields, by file and expression: compiled once,
    /// in the field's scope, for the field and every reference to its aliases.
    dyn_keys: FxMap<(u32, AstExpr), ExprId>,
    /// Host values to inject ([`Injection`]).
    pub(crate) injections: &'a [Injection<'a>],
    /// Doc comments of the field-chain heads above the field being compiled (`// d` of
    /// `// d\na: b: x`), which document the chain's leaf (Go's `ast.ResolveComments`).
    chain_docs: Vec<Arc<str>>,
    file: u32,
    ast: &'a Ast,
    src: &'a str,
}

impl<'a> Compiler<'a> {
    pub(crate) fn new(
        prog: &'a mut Program,
        int: &'a mut Interner,
        registry: &'a Registry,
        pkg: &'a str,
        imports: &'a dyn Fn(&str) -> Option<PkgId>,
        empty: &'a Ast,
    ) -> Self {
        Compiler {
            prog,
            int,
            registry,
            pkg,
            imports,
            errors: Vec::new(),
            legacy_embed: false,
            functions: false,
            try_owner: None,
            inferred: FxMap::default(),
            outer: FxMap::default(),
            frames: Vec::new(),
            file_scope: FxSet::default(),
            path: Vec::new(),
            used_lets: FxSet::default(),
            let_stack: Vec::new(),
            used_imports: FxSet::default(),
            keys: Vec::new(),
            dyn_keys: FxMap::default(),
            chain_docs: Vec::new(),
            injections: &[],
            file: 0,
            ast: empty,
            src: "",
        }
    }

    /// The injections at offset `at` of the current file (see [`Injection`]), compiled.
    pub(crate) fn injected(&mut self, at: u32, decl: bool) -> Vec<ExprId> {
        let file = self.file;
        let mut out = Vec::new();
        let injections = self.injections;
        for inj in injections {
            if inj.file != file || inj.at != at || inj.decl != decl {
                continue;
            }
            let saved = (self.file, self.ast, self.src);
            (self.file, self.ast, self.src) = (inj.ast_file, inj.ast, inj.src);
            out.push(self.expr(inj.expr));
            (self.file, self.ast, self.src) = saved;
        }
        out
    }

    /// One enclosing vertex in Go's `compile.Config.Scope`. Each frame
    /// corresponds to a real evaluation environment, from outer to inner.
    pub(crate) fn scope(&mut self, labels: impl Iterator<Item = Label>) {
        self.push_frame(1);
        for label in labels {
            let name = label.name(self.int);
            if cuecue_syntax::literal::is_valid_ident(&name)
                && Label::ident(self.int, &name, self.pkg) == label
            {
                self.bind(&name, Binding::Field(label));
            }
        }
    }

    pub(crate) fn expression(&mut self, source: SourceFile<'a>, x: AstExpr) -> ExprId {
        self.file = source.file;
        self.ast = source.ast;
        self.src = source.src;
        if !self.legacy_embed {
            self.prog.explicit_open.push(self.file);
        }
        self.expr(x)
    }

    /// Compiles every file to a struct literal expression; the package value is their
    /// unification.
    pub(crate) fn compile_files(&mut self, files: &[SourceFile<'a>]) -> Vec<ExprId> {
        for f in files {
            // Go's `compileFiles`: an anonymous file (no package or `package _`) declares
            // nothing for other files.
            let anon = f.ast.file.package.is_none_or(|p| f.ast.name(p.name) == "_");
            if anon {
                continue;
            }
            for d in &f.ast[f.ast.file.decls] {
                if let cuecue_syntax::Decl::Field(field) = d
                    && let cuecue_syntax::Label::Ident(id) = field.label
                {
                    self.file_scope.insert(f.ast.name(id.name).into());
                }
            }
        }
        let mut out = Vec::new();
        for f in files {
            self.file = f.file;
            self.ast = f.ast;
            self.src = f.src;
            self.used_imports.clear();
            let mut frame = Frame::default();
            // Go's `build.Instance` import checks look at the file's fields by name.
            let mut fields: FxMap<Box<str>, Pos> = FxMap::default();
            for d in &f.ast[f.ast.file.decls] {
                if let cuecue_syntax::Decl::Field(field) = d
                    && let cuecue_syntax::Label::Ident(id) = field.label
                {
                    fields.insert(f.ast.name(id.name).into(), self.pos(field.span));
                }
            }
            for spec in &f.ast[f.ast.file.imports] {
                self.add_import(&mut frame, spec, &mut fields);
            }
            self.frames.push(frame);
            let experiment = |name: &str| {
                f.ast[f.ast.file.attrs].iter().any(|a| {
                    a.name(self.src) == "experiment"
                        && a.body(self.src).split(',').any(|e| e.trim() == name)
                })
            };
            self.functions = experiment("functions");
            if experiment("shortcircuit") {
                self.prog.short_circuit.push(f.file);
            }
            if experiment("testing") {
                self.prog.testing.push(f.file);
            }
            if experiment("openlists") {
                self.prog.open_lists.push(f.file);
            }
            let explicit_open = if f.ast[f.ast.file.attrs]
                .iter()
                .any(|a| a.name(self.src) == "version")
            {
                f.ast.experiments().explicit_open
            } else {
                experiment("explicitopen") || !self.legacy_embed
            };
            if explicit_open {
                self.prog.explicit_open.push(f.file);
            }
            let decls = f.ast.file.decls;
            let start = f.ast.file_start();
            let span = Span::new(start, start);
            let e = self.struct_lit(decls, false, span, true);
            self.leading_attrs(f, e);
            self.prog.file_lits.insert(e);
            let names = f.ast.experiments().experiments().to_vec();
            (self.prog.file_heads).insert(e, (names, f.ast.file.package.is_some()));
            if let Some(doc) = self.file_doc() {
                let attrs = Vec::new();
                self.prog.meta.insert(
                    e,
                    crate::ir::FieldMeta {
                        doc: Some(doc),
                        attrs,
                        attr_pos: Vec::new(),
                        section: false,
                        trailing: None,
                    },
                );
            }
            self.pop_frame();
            out.push(e);
        }
        out
    }

    /// Attributes leading a file without a package clause or imports are declaration
    /// attributes of the file's struct: Go's `File.Preamble` ends at the last package clause
    /// or import declaration. The `@version` attribute declares the file's language version,
    /// not something of its value (`internal.VersionAttr`, the first `@version`).
    fn leading_attrs(&mut self, f: &SourceFile<'_>, e: ExprId) {
        if f.ast.file.package.is_some() || !f.ast[f.ast.file.imports].is_empty() {
            return;
        }
        let Ir::Struct(sid) = *self.prog.ir(e) else {
            return;
        };
        let mut attrs = Vec::new();
        let mut pos = Vec::new();
        let mut docs = Vec::new();
        let mut version = false;
        for a in &f.ast[f.ast.file.attrs] {
            let name = a.name(self.src);
            // Go's `internal.VersionAttr`: the first one.
            if name == "version" && !version {
                version = true;
                continue;
            }
            attrs.push((0, Arc::from(name), Arc::from(a.body(self.src))));
            pos.push(self.pos(a.span));
            let groups = self.ast.comments();
            docs.push(
                groups
                    .iter()
                    .find(|g| self.documents(g, a.span))
                    .map(|g| self.comment_text(g)),
            );
        }
        if attrs.is_empty() {
            return;
        }
        let n_old = self.prog.struct_attrs.get(&sid).map_or(0, Vec::len);
        if docs.iter().any(Option::is_some) || self.prog.struct_attr_docs.contains_key(&sid) {
            let mut old = self.prog.struct_attr_docs.remove(&sid).unwrap_or_default();
            old.resize(n_old, None);
            docs.extend(old);
            self.prog.struct_attr_docs.insert(sid, docs);
        }
        let old = self.prog.struct_attrs.remove(&sid).unwrap_or_default();
        let old_pos = self.prog.struct_attr_pos.remove(&sid).unwrap_or_default();
        attrs.extend(old);
        pos.extend(old_pos);
        self.prog.struct_attrs.insert(sid, attrs);
        self.prog.struct_attr_pos.insert(sid, pos);
    }

    fn add_import(
        &mut self,
        frame: &mut Frame,
        spec: &cuecue_syntax::ImportSpec,
        fields: &mut FxMap<Box<str>, Pos>,
    ) {
        let raw = spec.path.text(self.src);
        let Ok(Ok(path)) =
            cuecue_syntax::literal::unquote(raw).map(cuecue_syntax::literal::Unquoted::into_string)
        else {
            self.err_at(spec.path.start, format!("invalid import path: {raw}"));
            return;
        };
        let (base, qual) = match path.split_once(':') {
            Some((b, q)) => (b, Some(q)),
            None => (path.as_str(), None),
        };
        let default = qual
            .unwrap_or_else(|| base.rsplit('/').next().unwrap_or(base))
            .split('@')
            .next()
            .unwrap_or_default()
            .to_owned();
        let name = match spec.name {
            Some(id) => self.ast.name(id.name).to_owned(),
            None => default.clone(),
        };
        let alias = name != default;
        let pos = self.pos(spec.span);
        // Go's `loadFile`: an import named like a field of the file (or an earlier import)
        // is reported and not bound.
        if let Some(&prev) = fields.get(name.as_str()) {
            self.errors.push(CompileError {
                path: String::new(),
                prev: Some(prev),
                msg: format!("{name} redeclared as imported package name"),
                pos,
            });
            return;
        }
        fields.insert(name.as_str().into(), pos);
        let what = match spec.name {
            Some(_) => format!("\"{path}\" as {name}"),
            None => format!("\"{path}\""),
        };
        frame.imports.push((name.as_str().into(), what, pos));
        match (self.imports)(&path) {
            Some(pkg) => {
                let path = self.int.intern(&path);
                frame
                    .names
                    .insert(name.into(), Binding::Import(pkg, path, alias));
            }
            // Go's `Runtime.buildSpec`: a path without a dot names a builtin package. Its name
            // still resolves to the import (Go's `ImportReference` without an instance), which
            // is checked for use.
            None if !path.contains('.') => {
                let msg = format!("builtin package {path:?} undefined");
                self.errors.push(CompileError {
                    path: String::new(),
                    prev: None,
                    msg: msg.clone(),
                    pos,
                });
                let bottom = self.add(Ir::Bottom(Some(msg.into())), pos);
                frame
                    .names
                    .insert(name.into(), Binding::UndefinedBuiltin(bottom));
            }
            None => {
                self.err_at(
                    spec.span.start,
                    format!("package {path:?} imported but not defined in "),
                );
                frame
                    .names
                    .insert(name.into(), Binding::MissingImport(self.int.intern(&path)));
            }
        }
    }

    pub(crate) fn pos(&self, span: Span) -> Pos {
        Pos {
            file: self.file,
            offset: span.start,
        }
    }

    pub(crate) fn pos_of(&self, e: AstExpr) -> Pos {
        self.pos(self.ast[e].span)
    }

    pub(crate) fn add(&mut self, ir: Ir, pos: Pos) -> ExprId {
        self.prog.add(ir, pos)
    }

    /// Records an error and returns a bottom expression in its place.
    pub(crate) fn err(&mut self, pos: Pos, msg: impl Into<String>) -> ExprId {
        let msg: String = msg.into();
        self.errors.push(CompileError {
            path: self.path.join("."),
            prev: None,
            msg: msg.clone(),
            pos,
        });
        self.add(Ir::Bottom(Some(Arc::from(msg.as_str()))), pos)
    }

    fn err_at(&mut self, offset: u32, msg: String) {
        let pos = Pos {
            file: self.file,
            offset,
        };
        self.errors.push(CompileError {
            path: String::new(),
            prev: None,
            msg,
            pos,
        });
    }

    fn push_frame(&mut self, up: u32) {
        self.frames.push(Frame {
            up,
            ..Frame::default()
        });
    }

    /// Go compiles a let on its first lookup, marked while it compiles; a lookup that meets
    /// a marked let is "cyclic references in let clause or alias" (`lookupAlias`). cuecue
    /// compiles each let once, so this replays those lookups over the references of a
    /// frame: in compile order, and those within a let when the let is looked up.
    fn let_cycles(&mut self, refs: &[LetRefSite]) {
        fn lookup(
            refs: &[LetRefSite],
            within: &FxMap<LetId, Vec<usize>>,
            r: &LetRefSite,
            state: &mut FxMap<LetId, bool>,
            errs: &mut Vec<CompileError>,
        ) {
            match state.get(&r.target) {
                Some(true) => {}
                Some(false) => errs.push(CompileError {
                    path: r.path.clone(),
                    prev: None,
                    msg: "cyclic references in let clause or alias".into(),
                    pos: r.pos,
                }),
                None => {
                    state.insert(r.target, false);
                    for &i in within.get(&r.target).into_iter().flatten() {
                        crate::engine::grow_stack(|| lookup(refs, within, &refs[i], state, errs));
                    }
                    state.insert(r.target, true);
                }
            }
        }
        // done: true; being compiled: false.
        let mut state = FxMap::default();
        let mut errs = Vec::new();
        // The references within each let, in compile order.
        let mut within: FxMap<LetId, Vec<usize>> = FxMap::default();
        for (i, r) in refs.iter().enumerate() {
            if let Some(o) = r.owner {
                within.entry(o).or_default().push(i);
            }
        }
        for r in refs {
            lookup(refs, &within, r, &mut state, &mut errs);
        }
        self.errors.extend(errs);
    }

    fn pop_frame(&mut self) {
        if let Some(f) = self.frames.pop() {
            self.let_cycles(&f.let_refs);
            for (name, what, pos) in f.imports {
                if !self.used_imports.contains(&name) {
                    self.errors.push(CompileError {
                        path: String::new(),
                        prev: None,
                        msg: format!("imported and not used: {what}"),
                        pos,
                    });
                }
            }
            // Go's popScope: the unused aliases and lets, in source order.
            let mut unused: Vec<(Pos, Box<str>)> = f
                .lets
                .into_iter()
                .filter(|(_, _, id)| !self.used_lets.contains(id))
                .map(|(name, pos, _)| (pos, name))
                .chain(
                    (f.aliases.into_iter())
                        .filter(|a| !a.2)
                        .map(|(name, pos, _)| (pos, name)),
                )
                .collect();
            unused.sort_by(|a, b| (a.0.file, a.0.offset, &a.1).cmp(&(b.0.file, b.0.offset, &b.1)));
            for (pos, name) in unused {
                // Go reports it at the struct whose scope is closed (`c.path()`).
                self.errors.push(CompileError {
                    path: self.path.join("."),
                    prev: None,
                    msg: format!("unreferenced alias or let clause {name}"),
                    pos,
                });
            }
        }
    }

    fn bind(&mut self, name: &str, b: Binding) {
        if let Some(f) = self.frames.last_mut() {
            f.names.insert(name.into(), b);
        }
    }

    /// Resolves an identifier to an IR expression.
    pub(crate) fn resolve(&mut self, name: &str, pos: Pos) -> ExprId {
        if name == "_" {
            return self.add(Ir::Top, pos);
        }
        let mut up = 0u32;
        let mut found = None;
        let mut frame = 0;
        for (i, f) in self.frames.iter().enumerate().rev() {
            if let Some(b) = f.names.get(name) {
                found = Some(*b);
                frame = i;
                break;
            }
            up += f.up;
        }
        // Go's lookupAlias marks the alias used.
        if found.is_some() {
            let f = &self.frames[frame];
            let slot = match f.aliases.iter().position(|a| &*a.0 == name) {
                Some(j) => Some((frame, j)),
                None => f.alias_ref.get(name).copied(),
            };
            if let Some((fi, j)) = slot {
                self.frames[fi].aliases[j].2 = true;
            }
        }
        let ir = match found {
            Some(Binding::Field(label) | Binding::Var(label)) => Ir::FieldRef { up, label },
            Some(Binding::Let(id)) => {
                self.used_lets.insert(id);
                // The let of this frame whose expression holds the reference, if any.
                let owner = (self.let_stack.iter().rev())
                    .find(|(fi, _)| *fi == frame)
                    .map(|&(_, l)| l);
                let path = self.path.join(".");
                self.frames[frame].let_refs.push(LetRefSite {
                    target: id,
                    owner,
                    pos,
                    path,
                });
                Ir::LetRef { up, id }
            }
            Some(Binding::LabelAlias) => Ir::LabelRef { up },
            Some(Binding::ValueAlias) => Ir::ValueRef {
                up,
                field_alias: false,
            },
            Some(Binding::FieldAlias) => Ir::ValueRef {
                up,
                field_alias: true,
            },
            // Go: `Env(UpCount-1)`, the struct the value is evaluated in; with no struct
            // between, the field itself.
            Some(Binding::FieldValue(label)) if up == 0 => Ir::FieldRef { up, label },
            Some(Binding::FieldValue(_)) => Ir::ValueRef {
                up: up - 1,
                field_alias: false,
            },
            Some(Binding::LabelString(l)) => Ir::Str(Arc::from(l.name(self.int).as_str())),
            // Go's `LabelReference` for `K` outside the field's value (within it `K` is a
            // [`Binding::LabelAlias`]): the field is not on the stack, so it counts up through
            // every scope and reads the label of an environment that has none.
            Some(Binding::DynamicLabel) => Ir::LabelRef {
                up: self.frames.iter().map(|f| f.up).sum(),
            },
            Some(Binding::Dynamic(key)) => {
                let start = self.ast[key].span.start;
                if self.keys.iter().any(|&(f, s)| f == frame && start >= s) {
                    return self.err(pos, "cyclic reference in field alias");
                }
                let key = self.dynamic_key_in(key, frame);
                let index = self.add(Ir::Outer { up, x: key }, pos);
                // `up` reaches the struct holding the field, whose environment has no label.
                let x = self.add(
                    Ir::ValueRef {
                        up,
                        field_alias: true,
                    },
                    pos,
                );
                self.prog.ref_names.insert(x, Arc::from(name));
                Ir::Index { x, index }
            }
            Some(Binding::Import(p, path, alias)) => {
                self.used_imports.insert(name.into());
                let id = self.add(Ir::Import(p), pos);
                self.prog
                    .import_specs
                    .insert(id, (path, alias.then(|| Arc::from(name))));
                return id;
            }
            Some(Binding::MissingImport(path)) => {
                self.used_imports.insert(name.into());
                return self.err(pos, format!("import {:?} not found", self.int.str(path)));
            }
            Some(Binding::UndefinedBuiltin(bottom)) => {
                self.used_imports.insert(name.into());
                return bottom;
            }
            Some(Binding::ReservedParam) => return self.reserved_param(name, pos),
            None if self.file_scope.contains(name) => Ir::FieldRef {
                up,
                label: Label::ident(self.int, name, self.pkg),
            },
            None if !self.outer.is_empty()
                && let label = Label::ident(self.int, name, self.pkg)
                && let Some(&distance) = self.outer.get(&label) =>
            {
                Ir::FieldRef {
                    up: up + distance,
                    label,
                }
            }
            None if let Some(&id) = self.inferred.get(name) => Ir::Import(id),
            None => match self.predeclared(name, pos) {
                Some(e) => return e,
                None => return self.err(pos, format!("reference \"{name}\" not found")),
            },
        };
        // A field referred to by an alias (`X=a`, `a~X`, `a: X={...}`) keeps the alias name
        // for printing.
        let named = match (&ir, found) {
            (Ir::LabelRef { .. } | Ir::ValueRef { .. }, _) => true,
            (Ir::FieldRef { label, .. }, Some(Binding::Field(_) | Binding::FieldValue(_))) => {
                label.selector(self.int) != name
            }
            _ => false,
        };
        let id = self.add(ir, pos);
        if named {
            self.prog.ref_names.insert(id, Arc::from(name));
        }
        id
    }

    /// The label of an identifier in the current package.
    pub(crate) fn ident_label(&mut self, name: &str) -> Label {
        Label::ident(self.int, name, self.pkg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuecue_syntax::{FileId, parse_file};

    fn compile(src: &str) -> (Program, Vec<CompileError>) {
        let p = parse_file(src, FileId(0));
        let mut prog = Program::default();
        let mut int = Interner::default();
        let reg = Registry::with_core();
        let empty = Ast::default();
        let imports = |_: &str| None;
        let mut c = Compiler::new(&mut prog, &mut int, &reg, "", &imports, &empty);
        c.compile_files(&[SourceFile {
            file: 0,
            ast: &p.ast,
            src,
        }]);
        let errs = c.errors;
        (prog, errs)
    }

    #[test]
    fn resolves_and_reports() {
        let (_, errs) = compile("a: 1\nb: a\nc: {d: a, e: d}");
        assert!(errs.is_empty(), "{errs:?}");
        let (_, errs) = compile("a: {b: c}");
        assert_eq!(errs[0].msg, "reference \"c\" not found");
        assert_eq!(errs[0].path, "a.b");
        let (_, errs) = compile("let x = 1\na: 2");
        assert_eq!(errs[0].msg, "unreferenced alias or let clause x");
        let (_, errs) = compile("\"a\": 1\nb: a");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn dynamic_field_error_paths() {
        for (src, path) in [
            (r#"k: "s", (k): missing"#, "<unknown>"),
            (r#"k: "s", "\(k)": missing"#, "?"),
            (r#"for k in ["s"] {(k): missing}"#, "for[].<unknown>"),
        ] {
            let (_, errs) = compile(src);
            assert_eq!(errs.len(), 1, "{src}");
            assert_eq!(errs[0].path, path, "{src}");
            assert_eq!(errs[0].msg, r#"reference "missing" not found"#);
        }
    }

    #[test]
    fn names_for_printing() {
        let (prog, errs) =
            compile("a: {\n\tb: 1\n\tlet x = b\n\tc: x\n}\ne: [string]~(K,V): {k: K, v: V}");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(prog.let_name(LetId(0)), "x");
        let lets: Vec<_> = (0..prog.structs.len())
            .flat_map(|i| prog.struct_lets(crate::ir::StructId(u32::try_from(i).unwrap())))
            .collect();
        assert_eq!(lets, [&(1, LetId(0))]);
        let mut names: Vec<_> = prog.ref_names.values().map(|n| &**n).collect();
        names.sort_unstable();
        assert_eq!(names, ["K", "V"]);
    }

    #[test]
    fn attrs_docs_and_number_texts() {
        let src = "// Before.\npackage p\n\n// Floating.\n\n@jsonschema(id=\"x\")\na: {\n\t@b(c)\n\t// inner\n\n\td: 0x0F\n\te: -1_000\n\tf: 12\n}\n";
        let (prog, errs) = compile(src);
        assert!(errs.is_empty(), "{errs:?}");
        let attrs: Vec<_> = (0..prog.structs.len())
            .flat_map(|i| prog.struct_attrs(crate::ir::StructId(u32::try_from(i).unwrap())))
            .map(|(i, n, b)| format!("{i} {n} {b}"))
            .collect();
        assert_eq!(attrs, ["0 b c", "0 jsonschema id=\"x\""]);
        let mut texts: Vec<_> = prog.lit_texts.values().map(|t| &**t).collect();
        texts.sort_unstable();
        assert_eq!(texts, ["0x0F", "1_000"]);
        // The minus sign belongs to the unary expression. Only its
        // operand is a literal. Both keep their original source positions.
        let sign = src.find("-1_000").unwrap();
        assert!(prog.exprs.iter().any(|node| {
            matches!(node.ir, Ir::Unary { op: crate::ir::UnOp::Neg, x }
                if node.pos.offset as usize == sign
                    && prog.pos(x).offset as usize == sign + 1
                    && prog.lit_text(x) == Some("1_000"))
        }));
        let docs: Vec<_> = prog
            .meta
            .values()
            .filter_map(|m| m.doc.as_deref())
            .collect();
        assert_eq!(docs, ["Before.\nFloating."]);
    }

    #[test]
    fn sections_and_import_aliases() {
        let src =
            "a: 1\n\n// doc\nb: 2\n// doc\nc: 3\nd: {\n\n\te: 1\n\n\t[string]: int\n\tf: 1\n}\n";
        let (prog, errs) = compile(src);
        assert!(errs.is_empty(), "{errs:?}");
        let secs: Vec<_> = (0..prog.structs.len())
            .map(|i| prog.struct_sections(crate::ir::StructId(u32::try_from(i).unwrap())))
            .collect();
        // `d`'s struct: `e` is first, the pattern follows a blank line; the file: `b`.
        assert!(secs.contains(&&[1][..]), "{secs:?}");
        assert_eq!(secs.iter().filter(|s| !s.is_empty()).count(), 2);
        // `b`, `e` (first in `d`, after a blank line) and the pattern constraint, which
        // records its meta like a field.
        assert_eq!(prog.meta.values().filter(|m| m.section).count(), 3);

        let src = "import _s \"strings\"\nimport \"list\"\na: _s.ToUpper(\"x\")\nb: list.Sum\n";
        let p = parse_file(src, FileId(0));
        let mut prog = Program::default();
        let mut int = Interner::default();
        let reg = Registry::with_core();
        let empty = Ast::default();
        let imports = |_: &str| Some(PkgId(0));
        let mut c = Compiler::new(&mut prog, &mut int, &reg, "", &imports, &empty);
        c.compile_files(&[SourceFile {
            file: 0,
            ast: &p.ast,
            src,
        }]);
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        let mut imports: Vec<_> = prog
            .import_specs
            .iter()
            .map(|(e, (path, _))| (int.str(*path), prog.import_alias(*e)))
            .collect();
        imports.sort_unstable();
        assert_eq!(imports, [("list", None), ("strings", Some("_s"))]);
    }

    #[test]
    fn dynamic_aliases() {
        // Self-referential and forward references in label expressions (issues 2527, 2094).
        let (_, errs) = compile("a: {(x)~x: 3}");
        assert_eq!(errs[0].msg, "cyclic reference in field alias");
        assert_eq!(errs[0].path, "a");
        let (_, errs) = compile("(X)~Y: string\n(\"foo\")~X: \"bar\"");
        assert_eq!(errs[0].msg, "cyclic reference in field alias");
        let (_, errs) = compile("k: \"n\"\n(k)~(K,V): 1\nx: V\ny: K\n(K+\"2\")~Z: Z");
        assert!(errs.is_empty(), "{errs:?}");
    }
}
