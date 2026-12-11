//! The evaluation context: loaded files, compiled packages and their values.

use std::collections::HashMap;
use std::fmt::Write as _;

use cuecue_eval::builtin::Registry;
use cuecue_eval::{
    Bottom, ExportError, Exported, Injection, PkgId, Pos, Runtime, SourceFile, VertexId,
};
use cuecue_load::{FileSystem, Instance, Loader};
use cuecue_syntax::SourceMap;

use crate::error::{Diagnostic, Error};

/// A value in a [`Context`] (a cheap handle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Value(pub(crate) VertexId);

struct SrcFile {
    display: String,
    map: SourceMap,
    /// For generated text: `(text offset, source offset)` pairs mapping it back to `map`'s
    /// source.
    remap: Vec<(u32, u32)>,
}

/// How the data files of an instance become values (`cue`'s `-l`, `--with-context` and
/// `--list` flags).
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct DataOptions {
    /// Label expressions placing each document (`-l`), evaluated in the document (or, with
    /// `with_context`, in `{data, filename, index, recordCount}`).
    pub path: Vec<String>,
    pub with_context: bool,
    /// All documents form one list (per placement path).
    pub list: bool,
}

/// Holds everything one evaluation needs. Values are handles into it.
pub struct Context {
    pub(crate) rt: Runtime,
    files: Vec<SrcFile>,
    pkgs: HashMap<String, PkgId>,
    /// The import path each imported package was first written as, by package key.
    import_paths: HashMap<String, String>,
    anon: u32,
    /// Positions are shown relative to this directory of the loader's filesystem.
    dir: String,
    /// The filesystem root on disk, for decode errors that name a file without a position.
    os_root: Option<String>,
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
            import_paths: HashMap::new(),
            anon: 0,
            dir: String::new(),
            os_root: None,
        }
    }

    /// Loads the instances named by `cue`-style positional arguments, relative to `cwd`.
    pub fn load(
        &mut self,
        fs: &dyn FileSystem,
        cwd: &str,
        args: &[String],
    ) -> Result<Vec<Value>, Error> {
        self.set_dir(cwd, None);
        self.load_with(&Loader::new(fs, cwd), args)
    }

    /// Shows files in positions relative to `dir` (a directory of the loader's filesystem,
    /// usually its working directory). `os_root` is where the filesystem's root is on disk:
    /// data decode errors without a position name the file by its full path.
    pub fn set_dir(&mut self, dir: &str, os_root: Option<&str>) {
        dir.trim_start_matches("./")
            .trim_matches('/')
            .clone_into(&mut self.dir);
        self.os_root = os_root.map(|r| r.trim_end_matches('/').to_owned());
    }

    /// How `cue` shows a file: relative to the working directory, `-` for stdin.
    fn display(&self, path: &str) -> String {
        let path = path.trim_start_matches("./");
        if path == "-" || path.ends_with("/-") {
            return "-".into();
        }
        let mut d = self.dir.as_str();
        let mut up = String::new();
        loop {
            if d.is_empty() {
                return if up.is_empty() {
                    format!("./{path}")
                } else {
                    format!("{up}{path}")
                };
            }
            if let Some(r) = path.strip_prefix(d).and_then(|r| r.strip_prefix('/')) {
                return if up.is_empty() {
                    format!("./{r}")
                } else {
                    format!("{up}{r}")
                };
            }
            up.push_str("../");
            d = d.rsplit_once('/').map_or("", |(p, _)| p);
        }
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
    ///
    /// Data files of the instance (`cue export x.cue data.yaml`) are unified with it.
    pub fn build(&mut self, inst: &Instance) -> Result<Value, Error> {
        self.build_with(inst, &DataOptions::default())
    }

    /// Like [`Context::build`], placing data documents as `opts` says.
    pub fn build_with(&mut self, inst: &Instance, opts: &DataOptions) -> Result<Value, Error> {
        let id = self.compile_instance(inst, None)?;
        let root = Value(self.rt.root(id));
        if inst.data.is_empty() {
            return Ok(root);
        }
        // Go unifies the files sorted by name (`normalizeFiles`, as the loader sorts them):
        // the CUE files go where the first of them sorts among the data files (conflicts name
        // the later value first).
        let key = |p: &str| (p.matches('/').count(), p.to_owned());
        let mut vs = self.data(inst, opts)?;
        let at = match inst.files.first() {
            Some(f) if vs.len() == inst.data.len() => {
                let k = key(&f.path);
                inst.data.iter().filter(|d| key(&d.path) < k).count()
            }
            _ => 0,
        };
        vs.insert(at, root);
        Ok(self.unify(&vs))
    }

    /// The documents of the instance's data files, each its own value (placed by
    /// [`DataOptions::path`]); with [`DataOptions::list`], one list of all of them.
    pub fn data(&mut self, inst: &Instance, opts: &DataOptions) -> Result<Vec<Value>, Error> {
        // Documents left out by their labels are not data.
        let docs: Vec<_> = self
            .documents(inst, opts)?
            .into_iter()
            .filter_map(|(ls, fi, t)| Some((ls?, fi, t)))
            .collect();
        if opts.list {
            // One list per placement path, in order of first appearance.
            let mut groups: Vec<(Vec<String>, crate::data::Text)> = Vec::new();
            let mut file = 0;
            for (ls, fi, t) in docs {
                file = fi;
                let i = if let Some(i) = groups.iter().position(|(l, _)| *l == ls) {
                    i
                } else {
                    groups.push((ls, crate::data::Text::default()));
                    groups.len() - 1
                };
                let g = &mut groups[i].1;
                g.text.push_str(if g.text.is_empty() { "[" } else { ", " });
                g.append(&t);
            }
            let mut all = crate::data::Text::default();
            for (ls, mut g) in groups {
                g.text.push(']');
                crate::data::place(&mut all, &ls, &g);
            }
            return Ok(vec![self.compile_text(file, &all)?]);
        }
        let mut out = Vec::new();
        for (ls, fi, t) in docs {
            let mut all = crate::data::Text::default();
            crate::data::place(&mut all, &ls, &t);
            out.push(self.compile_text(fi, &all)?);
        }
        Ok(out)
    }

    /// The placement labels ([`DataOptions::path`]) of every document of the instance's data
    /// files, in order (for `cue import -l`); `None` for a null document the labels cannot be
    /// taken from, which `cue` leaves out.
    pub fn data_labels(
        &mut self,
        inst: &Instance,
        opts: &DataOptions,
    ) -> Result<Vec<Option<Vec<String>>>, Error> {
        Ok(self
            .documents(inst, opts)?
            .into_iter()
            .map(|(ls, ..)| ls)
            .collect())
    }

    /// The documents of the data files as CUE text, with their labels and file.
    #[allow(clippy::type_complexity)]
    fn documents(
        &mut self,
        inst: &Instance,
        opts: &DataOptions,
    ) -> Result<Vec<(Option<Vec<String>>, usize, crate::data::Text)>, Error> {
        let mut docs: Vec<(Option<Vec<String>>, usize, crate::data::Text)> = Vec::new();
        for df in &inst.data {
            let src = df.text().unwrap_or_default();
            let fi = self.add_file(self.display(&df.path), src, Vec::new());
            let fid = cuecue_syntax::FileId(u32::try_from(fi).unwrap_or(u32::MAX));
            // Text files (`.txt`, `text:`) are one string.
            if df.kind == cuecue_load::FileKind::Text {
                let mut t = crate::data::Text::default();
                t.map.push((0, 0));
                crate::data::quote(&mut t.text, src, '"');
                docs.push((opts.path.is_empty().then(Vec::new), fi, t));
                continue;
            }
            let data = df.decode(fid).map_err(|e| {
                let name = match &self.os_root {
                    Some(r) => format!("{r}/{}", df.path.trim_start_matches("./")),
                    None => df.path.clone(),
                };
                let mut d = Diagnostic {
                    path: String::new(),
                    msg: e.cue_message(&name),
                    positions: Vec::new(),
                    incomplete: false,
                };
                if e.location == cuecue_encoding::Location::Span
                    && let Some(sp) = e.span
                {
                    d.positions = self.positions(&[Pos {
                        file: u32::try_from(fi).unwrap_or(u32::MAX),
                        offset: sp.start,
                    }]);
                }
                Error {
                    diagnostics: vec![d],
                }
            })?;
            let json = matches!(
                df.kind,
                cuecue_load::FileKind::Json | cuecue_load::FileKind::Jsonl
            );
            let n = data.documents().len();
            for (index, doc) in data.documents().enumerate() {
                let mut t = crate::data::Text::default();
                t.node(doc, src, json);
                let labels = if opts.path.is_empty() {
                    Some(Vec::new())
                } else {
                    let scope = if opts.with_context {
                        let mut c = crate::data::Text::default();
                        c.text.push_str("data: ");
                        c.append(&t);
                        c.text.push_str("\nfilename: ");
                        let name = match &self.os_root {
                            Some(r) if df.path != "-" && !df.path.ends_with("/-") => {
                                format!("{r}/{}", df.path.trim_start_matches("./"))
                            }
                            _ => "-".to_owned(),
                        };
                        crate::data::quote(&mut c.text, &name, '"');
                        let _ = write!(c.text, "\nindex: {index}\nrecordCount: {n}\n");
                        c
                    } else {
                        let mut c = crate::data::Text::default();
                        c.append(&t);
                        c
                    };
                    let v = self.compile_text(fi, &scope)?;
                    let mut ls = Vec::new();
                    let mut failed = None;
                    for l in &opts.path {
                        match self.label(v, l) {
                            Ok(x) => ls.extend(x),
                            Err(e) => {
                                failed = Some(e);
                                break;
                            }
                        }
                    }
                    match failed {
                        // `cue` leaves out null documents that labels cannot be taken from.
                        Some(_)
                            if matches!(
                                doc.kind(),
                                cuecue_encoding::Kind::Null | cuecue_encoding::Kind::Empty
                            ) =>
                        {
                            None
                        }
                        Some(e) => return Err(e),
                        None => Some(ls),
                    }
                };
                docs.push((labels, fi, t));
            }
        }
        Ok(docs)
    }

    /// Evaluates `-l` label expression `l` in `scope` to labels: one for an expression, one
    /// per element of a full path (`a: "\(b)":`, identifiers taken literally).
    fn label(&mut self, scope: Value, l: &str) -> Result<Vec<String>, Error> {
        if l.trim_end().ends_with(':') {
            let mut out = Vec::new();
            for part in split_path(l) {
                let part = part.trim();
                if crate::data::is_ident(part) {
                    out.push(part.to_owned());
                } else {
                    out.extend(self.label(scope, part)?);
                }
            }
            return Ok(out);
        }
        let fail = |m: String| Error::msg(format!("error evaluating label {l}: {m}"));
        // Text that is not one expression is taken for a full path missing its colon.
        let parsed = cuecue_syntax::parse_file(l, cuecue_syntax::FileId(0));
        let is_expr = parsed.diagnostics.is_empty()
            && matches!(
                &parsed.ast[parsed.ast.file.decls],
                [cuecue_syntax::Decl::Embed(_)]
            );
        let v = self.compile_expr(scope, l).map_err(|e| {
            if is_expr {
                fail(
                    e.diagnostics
                        .first()
                        .map_or_else(String::new, |d| d.msg.clone()),
                )
            } else {
                Error::msg(format!(
                    "labels must be expressions (-l foo -l 'strings.ToLower(bar)') or full paths (-l '\"foo\": \"\\(strings.ToLower(bar))\":) : path {l:?} must end with a colon"
                ))
            }
        })?;
        match self.export(v) {
            Ok(cuecue_eval::Exported::String(_)) if !self.is_label(v) => Err(Error::msg(format!(
                "expression is not a valid label: {}",
                l.trim()
            ))),
            Ok(cuecue_eval::Exported::String(s)) => Ok(vec![s]),
            Ok(x) => Err(fail(x.to_json())),
            Err(e) => Err(fail(
                e.diagnostics
                    .first()
                    .map_or_else(String::new, |d| d.msg.clone()),
            )),
        }
    }

    /// Whether string value `v` is a single string, as a `-l` label must be: `cue` rejects
    /// one that is a disjunction even with a default (`*x | "foo"`).
    pub fn is_label(&mut self, v: Value) -> bool {
        self.disjunction(v).is_none()
    }

    /// Registers a source file for positions; returns its index.
    fn add_file(&mut self, display: String, src: &str, remap: Vec<(u32, u32)>) -> usize {
        self.files.push(SrcFile {
            display,
            map: SourceMap::new(src),
            remap,
        });
        self.files.len() - 1
    }

    /// Compiles generated CUE text whose positions map back to file `real`, as its own
    /// package.
    fn compile_text(&mut self, real: usize, t: &crate::data::Text) -> Result<Value, Error> {
        let fi = self.files.len();
        let f = &self.files[real];
        self.files.push(SrcFile {
            display: f.display.clone(),
            map: f.map.clone(),
            remap: t.map.clone(),
        });
        self.compile_file(fi, &t.text)
    }

    /// Compiles in-memory CUE source as its own anonymous package, such as CUE converted
    /// from a JSON Schema. Positions in it show as `display` (a path relative to the
    /// directory of [`Context::set_dir`], like `./schema.json`). Standard library imports
    /// resolve; other imports do not.
    pub fn compile_source(&mut self, display: &str, src: &str) -> Result<Value, Error> {
        let fi = self.add_file(display.to_owned(), src, vec![(0, 0)]);
        self.compile_file(fi, src)
    }

    /// [`Context::compile_source`] for CUE generated from `orig` (such as a JSON Schema):
    /// `map` pairs offsets in `src` with offsets in `orig`, sorted, and positions show in
    /// `orig`. An empty map shows positions in `src`.
    pub fn compile_source_mapped(
        &mut self,
        display: &str,
        src: &str,
        orig: &str,
        map: &[(u32, u32)],
    ) -> Result<Value, Error> {
        if map.is_empty() {
            return self.compile_source(display, src);
        }
        let fi = self.add_file(display.to_owned(), orig, map.to_vec());
        self.compile_file(fi, src)
    }

    /// Parses and compiles `text`, registered as file `fi`, as an anonymous package.
    fn compile_file(&mut self, fi: usize, text: &str) -> Result<Value, Error> {
        let file = u32::try_from(fi).unwrap_or(u32::MAX);
        let parsed = cuecue_syntax::parse_file(text, cuecue_syntax::FileId(file));
        if let Some(d) = parsed.diagnostics.first() {
            return Err(Error {
                diagnostics: vec![Diagnostic {
                    path: String::new(),
                    msg: d.message.clone(),
                    positions: self.positions(&[Pos {
                        file,
                        offset: d.span.start,
                    }]),
                    incomplete: false,
                }],
            });
        }
        self.anon += 1;
        let key = format!("data:{}", self.anon);
        let id = self.rt.declare_package(&key);
        let srcs = [SourceFile {
            file,
            ast: &parsed.ast,
            src: text,
        }];
        // Standard library imports (generated files import e.g. `strings`).
        let ast = &parsed.ast;
        let mut map: HashMap<String, PkgId> = HashMap::new();
        for spec in &ast[ast.file.imports] {
            let path = spec.path.text(text);
            let path = path.trim_matches('"');
            if let Some(p) = self.rt.builtin_package(path) {
                map.insert(path.to_owned(), p);
            }
        }
        let errs = self
            .rt
            .compile_package(id, &key, &srcs, &|p| map.get(p).copied());
        if !errs.is_empty() {
            return Err(self.compile_errors(&errs));
        }
        Ok(Value(self.rt.root(id)))
    }

    /// Compiles CUE expression `expr` in the scope of `scope`: identifiers refer to its
    /// fields, unresolved names such as `strings` to standard library packages (like
    /// `cue eval -e`). Positions in it show as `--expression`.
    pub fn compile_expr(&mut self, scope: Value, expr: &str) -> Result<Value, Error> {
        self.compile_expr_as(scope, expr, "--expression")
    }

    /// [`Context::compile_expr`] with positions in `expr` shown as `display` (`cue vet -d`
    /// shows `--schema`).
    pub fn compile_expr_as(
        &mut self,
        scope: Value,
        expr: &str,
        display: &str,
    ) -> Result<Value, Error> {
        let fi = self.add_file(display.into(), expr, vec![(0, 0)]);
        let file = u32::try_from(fi).unwrap_or(u32::MAX);
        // It must be one expression: a file of a single embedded declaration.
        let p = cuecue_syntax::parse_file(expr, cuecue_syntax::FileId(file));
        let err = |this: &Self, msg: String, offset: u32| Error {
            diagnostics: vec![Diagnostic {
                path: String::new(),
                msg,
                positions: this.positions(&[Pos { file, offset }]),
                incomplete: false,
            }],
        };
        if let Some(d) = p.diagnostics.first() {
            return Err(err(self, d.message.clone(), d.span.start));
        }
        let decls = &p.ast[p.ast.file.decls];
        match decls {
            [cuecue_syntax::Decl::Embed(_)] => {}
            [] => return Err(err(self, "expected operand, found 'EOF'".into(), 0)),
            _ => {
                let at = expr.find(':').unwrap_or(0);
                return Err(err(
                    self,
                    "expected 'EOF', found ':'".into(),
                    u32::try_from(at).unwrap_or(0),
                ));
            }
        }
        let (prefix, r) = self.rt.compile_expr(scope.0, file, expr);
        self.files[fi].remap = vec![(prefix, 0)];
        r.map(Value).map_err(|errs| self.compile_errors(&errs))
    }

    /// The unification of `values` (`a & b`).
    pub fn unify(&mut self, values: &[Value]) -> Value {
        if let [v] = values {
            return *v;
        }
        let ids: Vec<_> = values.iter().map(|v| v.0).collect();
        Value(self.rt.unify(&ids))
    }

    fn compile_errors(&self, errs: &[cuecue_eval::CompileError]) -> Error {
        Error {
            diagnostics: errs
                .iter()
                .map(|e| Diagnostic {
                    path: e.path.clone(),
                    msg: e.msg.clone(),
                    positions: self.positions(&[e.pos]),
                    incomplete: false,
                })
                .collect(),
        }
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
            positions: self.positions_from(&b.pos, b.primary),
            incomplete: b.is_incomplete(),
        });
        let mut children: Vec<&Bottom> = b.children.iter().map(|c| &**c).collect();
        if b.sorted_children {
            // Go's `errors.Sanitize`: by position (none first: file name, then offset), then
            // path, then message.
            let key = |c: &Bottom| {
                let pos = c.position().and_then(|p| {
                    let f = self.files.get(p.file as usize)?;
                    Some((f.display.clone(), p.offset))
                });
                let path = c.path.as_deref().map(|p| self.rt.path_string(p));
                (pos, path, c.msg.clone())
            };
            children.sort_by_cached_key(|c| key(c));
        }
        for c in children {
            self.push_bottom(out, path, c);
        }
    }

    fn positions(&self, ps: &[Pos]) -> Vec<String> {
        self.positions_from(ps, false)
    }

    /// Go's errors.Positions: the primary position (if any) first, the others sorted by file
    /// name and offset.
    fn positions_from(&self, ps: &[Pos], primary: bool) -> Vec<String> {
        let mut v: Vec<(String, u32, String)> = ps
            .iter()
            .filter_map(|p| {
                let f = self.files.get(p.file as usize)?;
                let off = match f.remap.partition_point(|&(g, _)| g <= p.offset) {
                    0 => f.remap.first().map_or(p.offset, |&(_, s)| s),
                    i => {
                        let (g, s) = f.remap[i - 1];
                        s + (p.offset - g)
                    }
                };
                let lc = f.map.line_col(off);
                // Go's token.Pos.Compare: by file name, then offset.
                Some((
                    f.display.clone(),
                    p.offset,
                    format!("{}:{}:{}", f.display, lc.line, lc.col),
                ))
            })
            .collect();
        let from = usize::from(primary && !v.is_empty());
        v[from..].sort();
        let mut out: Vec<String> = Vec::with_capacity(v.len());
        for (_, _, s) in v {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    /// The import path a package key was imported as (`mod.test/a/pkg` for `/a/pkg:pkg`);
    /// builtin packages are their own key.
    pub(crate) fn import_path<'a>(&'a self, key: &'a str) -> &'a str {
        self.import_paths.get(key).map_or(key, String::as_str)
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
                        "{}:{}:{}",
                        self.display(&f.path),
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
                    self.import_paths
                        .entry(k.clone())
                        .or_insert_with(|| imp.clone());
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
                display: self.display(&f.path),
                map: SourceMap::new(&f.src),
                remap: Vec::new(),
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
        let parsed = self.parse_injections(inst, base)?;
        let injections = injections(&parsed);
        let scope = if inst.import_path.is_empty() {
            key.as_str()
        } else {
            inst.import_path.as_str()
        };
        self.rt
            .set_language_version(inst.language_version.as_deref().unwrap_or(""));
        let errs =
            self.rt
                .compile_package_with(id, scope, &srcs, &|p| map.get(p).copied(), &injections);
        if !errs.is_empty() {
            return Err(self.compile_errors(&errs));
        }
        Ok(id)
    }

    /// Values injected by `-t` tags and `@embed`s, each parsed as its own file so that
    /// positions point into the embedded file: (target file, offset, decl, file, parse, text).
    #[allow(clippy::type_complexity)]
    fn parse_injections(
        &mut self,
        inst: &Instance,
        base: u32,
    ) -> Result<Vec<(u32, u32, bool, u32, cuecue_syntax::ParseResult, String)>, Error> {
        let mut parsed = Vec::new();
        for (i, f) in inst.files.iter().enumerate() {
            for inj in &f.injections {
                let (fi, text) = self.injected_text(f, inj)?;
                let fi = u32::try_from(fi).unwrap_or(u32::MAX);
                let p = cuecue_syntax::parse_file(&text, cuecue_syntax::FileId(fi));
                if let Some(d) = p.diagnostics.first() {
                    return Err(Error::msg(format!("injected value: {}", d.message)));
                }
                let file = base + u32::try_from(i).unwrap_or(0);
                parsed.push((file, inj.at, inj.decl, fi, p, text));
            }
        }
        Ok(parsed)
    }

    /// The CUE text of an injected value, registered as a file for positions (an embedded
    /// file's positions map back into it).
    fn injected_text(
        &mut self,
        f: &cuecue_load::File,
        inj: &cuecue_load::Injection,
    ) -> Result<(usize, String), Error> {
        use cuecue_load::{Content, FileKind, Injected};
        let (labels, file) = match &inj.value {
            Injected::Data { labels, file } => (labels, file),
            Injected::Cue(s) => {
                let fi = self.add_file(self.display(&f.path), s, Vec::new());
                return Ok((fi, s.clone()));
            }
            _ => return Err(Error::msg("unsupported injected value")),
        };
        let mut t = crate::data::Text::default();
        for l in labels {
            t.text.push('{');
            crate::data::quote(&mut t.text, l, '"');
            t.text.push_str(": ");
        }
        let src = match &file.content {
            Content::Text(s) => s.as_str(),
            Content::Bytes(_) => "",
        };
        match (&file.content, file.kind) {
            (Content::Bytes(b), _) => {
                t.map
                    .push((u32::try_from(t.text.len()).unwrap_or(u32::MAX), 0));
                t.text.push('\'');
                for &c in b {
                    match c {
                        b'\'' | b'\\' => {
                            t.text.push('\\');
                            t.text.push(char::from(c));
                        }
                        0x20..=0x7e => t.text.push(char::from(c)),
                        _ => {
                            let _ = write!(t.text, "\\x{c:02x}");
                        }
                    }
                }
                t.text.push('\'');
            }
            // CUE source from the host's embed decoder.
            (_, FileKind::Cue) => t.text.push_str(src),
            (_, FileKind::Text) => {
                t.map
                    .push((u32::try_from(t.text.len()).unwrap_or(u32::MAX), 0));
                crate::data::quote(&mut t.text, src, '"');
            }
            _ => {
                let data = file
                    .decode(cuecue_encoding::FileId(0))
                    .map_err(|e| Error::msg(e.cue_message(&file.path)))?;
                match data.documents().next() {
                    Some(doc) => t.node(
                        doc,
                        src,
                        matches!(file.kind, FileKind::Json | FileKind::Jsonl),
                    ),
                    // An empty YAML file.
                    None => t.text.push_str("*null | _"),
                }
            }
        }
        for _ in labels {
            t.text.push('}');
        }
        let shown = if file.kind == FileKind::Cue {
            &t.text
        } else {
            src
        };
        // `cue` shows embedded files without `./`.
        let display = self.display(&file.path);
        let display = display.strip_prefix("./").unwrap_or(&display).to_owned();
        let fi = self.add_file(display, shown, t.map);
        Ok((fi, t.text))
    }
}

/// The compiler's view of [`Context::parse_injections`].
#[allow(clippy::type_complexity)]
fn injections(
    parsed: &[(u32, u32, bool, u32, cuecue_syntax::ParseResult, String)],
) -> Vec<Injection<'_>> {
    parsed
        .iter()
        .filter_map(|(file, at, decl, fi, p, text)| {
            let expr = match p.ast[p.ast.file.decls].first() {
                Some(cuecue_syntax::Decl::Embed(e)) => *e,
                _ => return None,
            };
            Some(Injection {
                file: *file,
                at: *at,
                decl: *decl,
                ast_file: *fi,
                ast: &p.ast,
                src: text,
                expr,
            })
        })
        .collect()
}

/// The elements of a full label path `a: "b\(c)":`, split at top-level colons.
fn split_path(l: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut stack: Vec<u8> = Vec::new();
    let b = l.as_bytes();
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        let c = b[i];
        if stack.last() == Some(&b'"') {
            match c {
                b'\\' if b.get(i + 1) == Some(&b'(') => {
                    stack.push(b'(');
                    i += 1;
                }
                b'\\' => i += 1,
                b'"' => {
                    stack.pop();
                }
                _ => {}
            }
        } else {
            match c {
                b'"' | b'(' | b'[' | b'{' => stack.push(c),
                b')' | b']' | b'}' => {
                    stack.pop();
                }
                b':' if stack.is_empty() => {
                    out.push(&l[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn label_paths() {
        assert_eq!(
            super::split_path(r#"a: "x\(b: 1)y": c:"#),
            ["a", r#" "x\(b: 1)y""#, " c"]
        );
    }

    fn export_err(src: &str) -> Vec<(String, Vec<String>)> {
        let mut ctx = super::Context::new();
        let v = ctx.compile_str("x.cue", src).unwrap();
        let e = ctx.export_json(v).unwrap_err();
        e.diagnostics
            .into_iter()
            .map(|d| (d.msg, d.positions))
            .collect()
    }

    #[test]
    fn error_positions() {
        // Sorted by file and offset, unless the error has a primary position.
        let e = export_err("a: int\nb: \"x\\(a)\"\n");
        let (msg, pos) = &e[1];
        assert!(msg.contains("invalid interpolation"), "{msg}");
        assert_eq!(pos.len(), 2);
        assert!(
            pos[0].ends_with("1:4") && pos[1].ends_with("2:4"),
            "{pos:?}"
        );
        // A selector error: the selector first, then the selected struct.
        let e = export_err("x: {a: 1}\ny: x.b\n");
        let (msg, pos) = &e[0];
        assert!(msg.contains("undefined field: b"), "{msg}");
        assert!(
            pos[0].ends_with("2:6") && pos[1].ends_with("1:1"),
            "{pos:?}"
        );
    }

    #[test]
    fn failed_bound_is_reported_at_the_bound_first() {
        let e = export_err("b: 5\nb: <3\n");
        let (msg, pos) = &e[0];
        assert!(msg.contains("out of bound <3"), "{msg}");
        assert!(
            pos[0].ends_with("2:4") && pos[1].ends_with("1:4"),
            "{pos:?}"
        );
    }

    #[test]
    fn builtin_over_its_own_struct_is_a_cycle_not_a_crash() {
        let start = std::time::Instant::now();
        let e = export_err(
            "import \"list\"\nf: {\n\ta: 3\n\ttotal: list.Sum([for _, v in f {v}])\n}\n",
        );
        assert!(e[0].0.contains("structural cycle"), "{e:?}");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn printing_recursive_optional_field_terminates() {
        let mut ctx = super::Context::new();
        let v = ctx
            .compile_str("x.cue", "Foo: {foo?: Foo, bar: string}\n")
            .unwrap();
        let opts = crate::PrintOptions {
            optional: true,
            ..crate::PrintOptions::default()
        };
        assert!(ctx.print(v, &opts).contains("foo?:"));
    }
}
