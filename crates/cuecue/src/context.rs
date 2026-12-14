//! The evaluation context: loaded files, compiled packages and their values.

mod incremental;
pub use incremental::IncrementalBuild;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cuecue_eval::builtin::Registry;
use cuecue_eval::{
    Bottom, ExportError, Exported, Injection, PkgId, Pos, Runtime, SourceFile, VertexId,
};
use cuecue_load::{FileSystem, ImportFingerprints, Instance, Loader};
use cuecue_syntax::SourceMap;

use crate::error::{Diagnostic, Error};
use cuecue_pkg::encoding::yaml::YamlMetadata;

/// Options for [`Context::export_with_options`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ExportOptions<'a> {
    /// Write incomplete values as null. Conflicts and host limits still fail.
    pub lenient: bool,
    /// An empty slice exports the whole value. Otherwise return a struct
    /// keyed by the requested CUE paths, in order, without duplicate keys.
    pub paths: &'a [crate::Path],
}

/// The identity of one evaluation context. It stays valid when the context moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContextId(usize);

impl ContextId {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self(
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .expect("context IDs exhausted"),
        )
    }

    pub(crate) fn value(self, vertex: VertexId) -> Value {
        Value {
            vertex,
            context: self,
            parent: None,
        }
    }
}

/// A handle into one [`Context`]. Use [`Value::context_id`] to check its origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Value {
    vertex: VertexId,
    context: ContextId,
    parent: Option<NonZeroU32>,
}

impl Value {
    /// The identity of the context that created this value.
    pub fn context_id(self) -> ContextId {
        self.context
    }

    #[track_caller]
    pub(crate) fn vertex(self, context: ContextId) -> VertexId {
        assert_eq!(
            self.context, context,
            "value belongs to a different CUE context"
        );
        self.vertex
    }

    pub(crate) fn with_vertex(self, vertex: VertexId) -> Self {
        Self { vertex, ..self }
    }

    /// Use only for a value from the active [`Context::in_call`] callback.
    /// A builtin result is bound to the evaluator that invoked the callback.
    pub fn to_builtin(self) -> crate::builtin::Val {
        crate::builtin::Val::vertex(self.vertex)
    }
}

/// Options for compiling CUE sources or loaded instances.
#[derive(Clone, Copy, Debug, Default)]
pub struct CompileOptions<'a> {
    /// Resolve free names in this value and its ancestors, from this context.
    pub scope: Option<Value>,
    /// Package identity for hidden fields. Empty uses the file's package.
    pub import_path: &'a str,
    /// Resolve unbound identifiers to uniquely named builtin packages.
    pub infer_builtins: bool,
}

#[derive(Clone, Copy)]
enum SourceMode<'a> {
    Data(Option<&'a str>),
    Cue(CompileOptions<'a>),
}

#[derive(Clone)]
enum Syntax {
    Package(Arc<Instance>, usize),
    Direct(Arc<cuecue_syntax::Ast>, Arc<str>),
}

pub(crate) type SchemaHeads = HashMap<String, (cuecue_load::Interpretation, Vec<String>)>;

#[derive(Clone)]
struct SrcFile {
    /// File comments of the standalone schemas compiled in this build.
    schema_heads: Option<Arc<SchemaHeads>>,
    syntax: Option<Syntax>,
    display: String,
    /// The file name positions sort by (Go's `token.Pos.Compare`): the loader's path of a
    /// loaded file, else `display`.
    key: String,
    /// A file the loader read, whose `key` is a path.
    loaded: bool,
    map: SourceMap,
    /// For generated text: `(text offset, source offset)` pairs mapping it back to `map`'s
    /// source.
    remap: Vec<(u32, u32)>,
}

impl SrcFile {
    fn sort_name(&self) -> String {
        if self.loaded {
            abs_key(&self.key)
        } else {
            self.key.clone()
        }
    }

    /// Generated syntax such as a TOML time validator has no source of its own.
    fn source_offset(&self, offset: u32) -> Option<u32> {
        let i = self.remap.partition_point(|&(g, _)| g <= offset);
        let (g, s) = match i {
            0 => self
                .remap
                .first()
                .map_or((offset, offset), |&(_, s)| (offset, s)),
            _ => self.remap[i - 1],
        };
        (s != crate::data::NOPOS).then(|| s + (offset - g))
    }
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
    /// The schema data files read with the protobuf JSON interpretation (`pb:`) are
    /// rewritten against (`cue`'s `-d` schema, else the instance); [`Context::build_with`]
    /// defaults it to the instance's CUE value.
    pub schema: Option<Value>,
    /// The instance whose value at their placement (`-l`, `--list`, `--with-context`) such
    /// documents are rewritten against once more, as `cue` does; [`Context::build_with`]
    /// defaults it to the instance's CUE value.
    pub instance: Option<Value>,
    /// The data files follow the CUE files: `cue cmd` adds them to the package after its
    /// files (Go's `mergeToolData`), as other commands add them to CUE files named next to
    /// a package (`buildInstances`). Otherwise the data is unified with the CUE files, in
    /// that order (`instanceIterator.value`).
    pub after_files: bool,
}

/// Import aliases and version qualifiers for the same resolved package must
/// share one hidden field namespace. Source positions also depend on the cwd.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ImportKey {
    package: String,
    module: Option<String>,
    dir: String,
    fingerprint: u64,
    scope: Option<Value>,
    infer_builtins: bool,
    import_path: String,
}

#[derive(Clone, Default)]
struct Sources {
    files: Vec<SrcFile>,
    instances: HashMap<PkgId, Arc<Instance>>,
}

type ImportCache = Arc<HashMap<ImportKey, PkgId>>;

/// Holds everything one evaluation needs. Values are handles into it.
///
/// Methods that inspect a value panic if it belongs to another context.
pub struct Context {
    pub(crate) id: ContextId,
    pub(crate) rt: Runtime,
    // Go's linkParent preserves the path through a shared value. Intern
    // each parent once so repeated walks reuse the same handles.
    parents: Vec<Value>,
    parent_ids: HashMap<Value, NonZeroU32>,
    pkgs: ImportCache,
    limits_revision: u64,
    imported_lets: u32,
    pub(crate) ranges: HashMap<String, cuecue_syntax::Ast>,
    anon: u32,
    /// Positions are shown relative to this directory of the loader's filesystem.
    dir: String,
    /// The filesystem root on disk, for decode errors that name a file without a position.
    os_root: Option<String>,
    /// Converts data files read as schemas ([`Context::set_interpreter`]).
    pub(crate) interpreter: Option<crate::interpret::Interpreter>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("files", &self.file_count())
            .finish_non_exhaustive()
    }
}

/// Go's `adt.counts`: the evaluation statistics of every context dropped so far.
static TOTAL_STATS: std::sync::Mutex<Option<cuecue_eval::Stats>> = std::sync::Mutex::new(None);

/// The evaluation statistics of every [`Context`] dropped so far (Go's `adt.TotalStats`).
pub fn total_stats() -> cuecue_eval::Stats {
    TOTAL_STATS.lock().ok().and_then(|s| *s).unwrap_or_default()
}

/// A context adds its statistics to [`total_stats`] when it is done (Go's `adt.AddStats`).
impl Drop for Context {
    fn drop(&mut self) {
        let s = self.stats();
        if let Ok(mut t) = TOTAL_STATS.lock() {
            t.get_or_insert_default().add(&s);
        }
    }
}

impl Default for Context {
    fn default() -> Self {
        Context::new()
    }
}

/// The predeclared builtins and the standard library: what [`Context::new`] registers, to
/// which hosts add their own packages for [`Context::with_registry`].
pub fn registry() -> Registry {
    let mut reg = Registry::with_core();
    cuecue_pkg::register_all(&mut reg);
    reg
}

impl Context {
    /// The identity shared by this context and all its values.
    pub fn id(&self) -> ContextId {
        self.id
    }

    /// A context with the predeclared builtins and the standard library.
    pub fn new() -> Context {
        Context::with_registry(registry())
    }

    /// Set optional evaluation budgets. The default has no limits.
    pub fn set_limits(&mut self, limits: crate::Limits) {
        self.rt.set_limits(limits);
    }

    /// Limit the sizes of individual strings, bytes, lists and structs during
    /// evaluation. A limit violation stops the current context. Use [`Self::fresh`]
    /// to start a new job with the same limits.
    pub fn set_size_limits(&mut self, limits: crate::SizeLimits) {
        // Imports are lazy. A package compiled under these limits may have
        // evaluated its intermediates while a different limit was in force.
        if self.rt.size_limits() != limits {
            self.pkgs = ImportCache::default();
            self.limits_revision += 1;
            self.rt.set_size_limits(limits);
        }
    }

    /// Reserved capacity of the vertex and environment arenas in bytes.
    /// This excludes source files, compiled expressions and separate payloads.
    pub fn arena_bytes(&self) -> usize {
        self.rt.arena_bytes()
    }

    /// The current host stop reason, independent of CUE evaluation errors.
    pub fn stop_reason(&self) -> Option<&'static str> {
        self.rt.stop_reason()
    }

    // A stopped evaluation must not keep accumulating sources and package
    // roots when a host retries a build in the same context.
    pub(crate) fn check_running(&self) -> Result<(), Error> {
        match self.stop_reason() {
            Some(reason) => Err(Error::msg(reason)),
            None => Ok(()),
        }
    }

    /// Runs `f` on the arguments of builtin call `call` with a context over the evaluator
    /// running it: how a host builtin package (registered with [`Context::with_registry`])
    /// inspects its arguments with this API, as Go's builtins work on `cue.Value`s. The values
    /// are only valid during `f`. They retain the source positions of the calling context.
    pub fn in_call<R>(
        call: &mut cuecue_eval::builtin::Call<'_>,
        f: impl FnOnce(&mut Context, &[Value]) -> R,
    ) -> R {
        call.with_runtime(|rt, args| {
            let mut ctx = Context::with_registry(Registry::default());
            std::mem::swap(&mut ctx.rt, rt);
            ctx.sources_mut();
            let args: Vec<Value> = args.iter().map(|&v| ctx.id.value(v)).collect();
            let r = f(&mut ctx, &args);
            std::mem::swap(&mut ctx.rt, rt);
            r
        })
    }

    /// The evaluation statistics of this context so far.
    pub fn stats(&self) -> cuecue_eval::Stats {
        self.rt.stats()
    }

    pub(crate) fn child(&mut self, parent: Value, id: VertexId) -> Value {
        if parent.parent.is_none() && self.rt.parent(id) == Some(parent.vertex(self.id)) {
            return self.id.value(id);
        }
        let link = *self.parent_ids.entry(parent).or_insert_with(|| {
            self.parents.push(parent);
            NonZeroU32::new(
                self.parents
                    .len()
                    .try_into()
                    .expect("too many parent links"),
            )
            .expect("just added a parent")
        });
        Value {
            parent: Some(link),
            ..self.id.value(id)
        }
    }

    pub(crate) fn linked_parent(&self, v: Value) -> Option<Value> {
        v.vertex(self.id);
        v.parent.map(|i| self.parents[i.get() as usize - 1])
    }

    pub(crate) fn path_labels(&self, mut v: Value) -> Vec<cuecue_eval::Label> {
        let mut tail = Vec::new();
        while let Some(parent) = self.linked_parent(v) {
            tail.push(self.rt.label(v.vertex(self.id)));
            v = parent;
        }
        let mut path = self.rt.path_labels(v.vertex(self.id));
        path.extend(tail.into_iter().rev());
        path
    }

    /// The package or file value `v` is part of, which references within it are relative to.
    pub fn root_of(&self, v: Value) -> Value {
        self.id.value(self.rt.root_of(v.vertex(self.id)))
    }

    /// Go's `Value.BuildInstance`. Only a package root has a build instance.
    /// For an imported reference, use the root from [`Context::reference_path`].
    pub fn build_instance(&mut self, v: Value) -> Option<&Instance> {
        let (id, builtin) = self.rt.root_package(v.vertex(self.id))?;
        if let Some(path) = builtin
            && !self.sources().instances.contains_key(&id)
        {
            let instance = Arc::new(Instance::builtin(path));
            self.sources_mut().instances.insert(id, instance);
        }
        self.sources().instances.get(&id).map(Arc::as_ref)
    }

    pub(crate) fn compiled_instance(&self, v: Value) -> Option<&Instance> {
        let (id, _) = self.rt.root_package(v.vertex(self.id))?;
        self.sources().instances.get(&id).map(Arc::as_ref)
    }

    /// A context with the given builtin packages (stdlib, host packages).
    pub fn with_registry(registry: Registry) -> Context {
        // Go's runtime reads `CUE_DEBUG` when it is made (`cuedebug.Init` in `runtime.New`).
        let mut rt = Runtime::new(registry);
        rt.set_sort_fields(crate::DebugFlags::from_env().sort_fields);
        Self::from_runtime(rt)
    }

    /// Make a context with the same registry, interpreter, paths and budgets.
    /// No source files, values, cached imports or cancellation signal are shared.
    /// Use `ctx = ctx.fresh()` between independent jobs to release the old
    /// arenas. Old values belong only to the original context.
    #[must_use]
    pub fn fresh(&self) -> Self {
        let mut next = Self::from_runtime(self.rt.fresh());
        next.dir.clone_from(&self.dir);
        next.os_root.clone_from(&self.os_root);
        next.interpreter.clone_from(&self.interpreter);
        next
    }

    /// Request a handle that can cancel this context at an evaluation step.
    /// Cancellation is permanent. Use [`Context::fresh`] for the next job.
    pub fn cancel_token(&mut self) -> crate::CancelToken {
        self.rt.cancel_token()
    }

    fn sources(&self) -> &Sources {
        self.rt.host_sources().expect("context source table")
    }

    fn sources_mut(&mut self) -> &mut Sources {
        self.rt.host_sources_mut()
    }

    fn from_runtime(mut rt: Runtime) -> Context {
        rt.host_sources_mut::<Sources>();
        Context {
            id: ContextId::new(),
            rt,
            parents: Vec::new(),
            parent_ids: HashMap::new(),
            pkgs: ImportCache::default(),
            limits_revision: 0,
            imported_lets: 0,
            ranges: HashMap::new(),
            anon: 0,
            dir: String::new(),
            os_root: None,
            interpreter: None,
        }
    }

    /// Loads the instances named by `cue`-style positional arguments, relative to `cwd`.
    pub fn load(
        &mut self,
        fs: &dyn FileSystem,
        cwd: &str,
        args: &[String],
    ) -> Result<Vec<Value>, Error> {
        self.check_running()?;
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
    pub fn display(&self, path: &str) -> String {
        let path = path.trim_start_matches("./");
        if path == "-" || path.ends_with("/-") {
            return "-".into();
        }
        let mut d = self.dir.as_str();
        let mut up = String::new();
        // Go's `errors` `relPath`: `./` only before a path that does not start with a dot.
        loop {
            if d.is_empty() {
                return if up.is_empty() && !path.starts_with('.') {
                    format!("./{path}")
                } else {
                    format!("{up}{path}")
                };
            }
            if let Some(r) = path.strip_prefix(d).and_then(|r| r.strip_prefix('/')) {
                return if up.is_empty() && !r.starts_with('.') {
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
        let built = self.load_instances(loader, args, &crate::ArgOptions::default())?;
        Ok(built.values.into_iter().map(|s| s.value).collect())
    }

    /// Builds an instance loaded by the host (who may keep it for
    /// [`Instance::fingerprint`]/[`Instance::dependencies`]).
    ///
    /// Data files of the instance (`cue export x.cue data.yaml`) are unified with it.
    /// If this context has stopped, subsequent builds return the stop reason.
    /// Use [`Context::fresh`] to start a new job.
    pub fn build(&mut self, inst: &Instance) -> Result<Value, Error> {
        self.build_with(inst, &DataOptions::default())
    }

    /// Like [`Context::build`], placing data documents as `opts` says.
    pub fn build_with(&mut self, inst: &Instance, opts: &DataOptions) -> Result<Value, Error> {
        self.build_configured(inst, opts, CompileOptions::default())
    }

    /// Build a loaded instance with the same scope, builtin inference and
    /// import path options as [`Context::compile_str_with`]. The options also
    /// apply to imported instances. The scope supplies only unresolved names.
    ///
    /// # Errors
    /// Returns diagnostics if a file or one of its imports cannot be compiled.
    pub fn build_with_options(
        &mut self,
        inst: &Instance,
        options: CompileOptions<'_>,
    ) -> Result<Value, Error> {
        self.build_configured(inst, &DataOptions::default(), options)
    }

    fn build_configured(
        &mut self,
        inst: &Instance,
        opts: &DataOptions,
        options: CompileOptions<'_>,
    ) -> Result<Value, Error> {
        self.check_running()?;
        let id = self.compile_instance(
            Arc::new(inst.clone()),
            None,
            None,
            options,
            &inst.import_fingerprints(),
        )?;
        let root = self.id.value(self.rt.root(id));
        if inst.data.is_empty() {
            return Ok(root);
        }
        // The data files are files of the instance (Go's `placeOrphans` adds them to it):
        // hidden labels placed by `-l` are the package's.
        let scope = self.rt.package_scope(root.vertex(self.id));
        let mut vs = if inst
            .data
            .iter()
            .any(|d| d.protobuf || d.kind == cuecue_load::FileKind::Textproto)
        {
            // `cue`'s schema for the protobuf interpretations is the instance.
            let mut o = opts.clone();
            o.schema = o.schema.or(Some(root));
            o.instance = o.instance.or(Some(root));
            self.data_in(inst, &o, Some(&scope))?
        } else {
            self.data_in(inst, opts, Some(&scope))?
        };
        let at = if opts.after_files { 0 } else { vs.len() };
        vs.insert(at, root);
        Ok(self.unify(&vs))
    }

    /// The documents of the instance's data files, each its own value (placed by
    /// [`DataOptions::path`]); with [`DataOptions::list`], one list of all of them.
    pub fn data(&mut self, inst: &Instance, opts: &DataOptions) -> Result<Vec<Value>, Error> {
        self.data_in(inst, opts, None)
    }

    /// [`Context::data`] with hidden labels in package scope `scope` (else their own).
    fn data_in(
        &mut self,
        inst: &Instance,
        opts: &DataOptions,
        scope: Option<&str>,
    ) -> Result<Vec<Value>, Error> {
        // Documents left out by their labels are not data.
        let docs: Vec<_> = self
            .documents(inst, opts)?
            .into_iter()
            .filter_map(|(ls, fi, t)| Some((ls?, fi, t)))
            .collect();
        if opts.list {
            // One list per placement path, in order of first appearance.
            let mut groups: Vec<(Vec<crate::data::Label>, crate::data::Text)> = Vec::new();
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
                if g.text.is_empty() {
                    // The list `cue` builds has no position.
                    g.map.push((0, crate::data::NOPOS));
                }
                g.text.push_str(if g.text.is_empty() { "[" } else { ", " });
                g.append(&t);
            }
            let mut all = crate::data::Text::default();
            for (ls, mut g) in groups {
                g.text.push(']');
                crate::data::place(&mut all, &ls, &g);
            }
            return Ok(vec![self.compile_text(file, &all, scope)?]);
        }
        let mut out = Vec::new();
        let mut diagnostics = Vec::new();
        for (ls, fi, t) in docs {
            let mut all = crate::data::Text::default();
            crate::data::place(&mut all, &ls, &t);
            all.embedded_document = ls.is_empty() && t.embedded_document;
            match self.compile_text(fi, &all, scope) {
                Ok(value) => out.push(value),
                Err(err) => diagnostics.extend(err.diagnostics),
            }
        }
        if diagnostics.is_empty() {
            Ok(out)
        } else {
            Err(Error { diagnostics })
        }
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
            .map(|(ls, ..)| ls.map(|ls| ls.into_iter().map(|l| l.name).collect()))
            .collect())
    }

    /// The documents of the data files as CUE text, with their labels and file.
    #[allow(clippy::type_complexity)]
    fn documents(
        &mut self,
        inst: &Instance,
        opts: &DataOptions,
    ) -> Result<Vec<(Option<Vec<crate::data::Label>>, usize, crate::data::Text)>, Error> {
        self.check_running()?;
        let mut docs: Vec<(Option<Vec<crate::data::Label>>, usize, crate::data::Text)> = Vec::new();
        let mut heads = SchemaHeads::new();
        for df in &inst.data {
            let src = df.text().unwrap_or_default();
            let fi = self.add_loaded_file(&df.path, src);
            let fid = cuecue_syntax::FileId(u32::try_from(fi).unwrap_or(u32::MAX));
            if let Some((labels, t)) = self.textproto_document(df.kind, opts, fi, src)? {
                docs.push((labels, fi, t));
                continue;
            }
            let data = df
                .decode(fid)
                .map_err(|e| self.decode_error(&df.path, fi, &e))?;
            let n = data.documents().len();
            for (index, doc) in data.documents().enumerate() {
                // The document as decoded (what `--with-context` shows as `data`), and as
                // interpreted.
                let orig = crate::data::Text::document(doc, src, df.kind);
                let mut pb = if df.protobuf {
                    // Go's `Decoder.RewriteFile` against the schema.
                    let Some(schema) = opts.schema else {
                        return Err(Error::msg(
                            "no schema specified for protobuf interpretation.",
                        ));
                    };
                    let mut node = crate::jsonpb::Node::new(doc);
                    let path = self.path_string(schema);
                    self.pb_rewrite(schema, &path, &mut node, fi)?;
                    Some(node)
                } else {
                    None
                };
                let mut t = crate::data::Text::default();
                if let Some(node) = &pb {
                    node.render(&mut t);
                } else if let Some(text) =
                    self.interpret_document(df, &data, doc, inst, opts, &mut heads)?
                {
                    t = text;
                } else {
                    t.append(&orig);
                    t.embedded_document = orig.embedded_document;
                }
                let labels = if opts.path.is_empty() {
                    Some(Vec::new())
                } else {
                    let scope = if opts.with_context {
                        self.document_context(&orig, &df.path, index, n)
                    } else {
                        let mut c = crate::data::Text::default();
                        c.append(&t);
                        c
                    };
                    let v = self.compile_text(fi, &scope, None)?;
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
                // Go's `placeOrphans`: placed documents are rewritten again, against the
                // instance at their placement.
                if let Some(node) = &mut pb
                    && let (Some(inst), Some(ls)) = (opts.instance, &labels)
                    && (!opts.path.is_empty() || opts.list || opts.with_context)
                {
                    self.pb_placed(inst, ls, opts.list, node, fi)?;
                    t = crate::data::Text::default();
                    node.render(&mut t);
                }
                docs.push((labels, fi, t));
            }
        }
        // Each separate document and each combined value must retain the
        // first document's comments from every schema of this revision.
        if !heads.is_empty() && inst.files.is_empty() {
            let heads = Arc::new(heads);
            let files = &mut self.sources_mut().files;
            for (_, file, _) in &docs {
                files[*file].schema_heads = Some(Arc::clone(&heads));
            }
        }
        Ok(docs)
    }

    /// The original document and its source details for `--with-context`.
    fn document_context(
        &self,
        original: &crate::data::Text,
        path: &str,
        index: usize,
        count: usize,
    ) -> crate::data::Text {
        let mut scope = crate::data::Text::default();
        scope.text.push_str("data: ");
        scope.append(original);
        scope.text.push_str("\nfilename: ");
        let name = match &self.os_root {
            Some(root) if path != "-" && !path.ends_with("/-") => {
                format!("{root}/{}", path.trim_start_matches("./"))
            }
            _ => "-".to_owned(),
        };
        crate::data::quote(&mut scope.text, &name);
        let _ = write!(scope.text, "\nindex: {index}\nrecordCount: {count}\n");
        scope
    }

    pub(crate) fn schema_heads(&self, value: Value) -> Option<&SchemaHeads> {
        if value.context_id() != self.id {
            return None;
        }
        let pos = self.rt.position(value.vertex(self.id))?;
        self.sources()
            .files
            .get(pos.file as usize)?
            .schema_heads
            .as_deref()
    }

    /// Decode textproto against its schema. The generated text has no positions.
    #[allow(clippy::type_complexity)]
    fn textproto_document(
        &mut self,
        kind: cuecue_load::FileKind,
        opts: &DataOptions,
        fi: usize,
        src: &str,
    ) -> Result<Option<(Option<Vec<crate::data::Label>>, crate::data::Text)>, Error> {
        if kind != cuecue_load::FileKind::Textproto {
            return Ok(None);
        }
        let mut d = crate::textproto::Decoder {
            ctx: self,
            file: u32::try_from(fi).unwrap_or(u32::MAX),
            errs: Vec::new(),
        };
        let Some(text) = d.parse(opts.schema, src) else {
            return Err(Error {
                diagnostics: d.errs,
            });
        };
        let t = crate::data::Text {
            text,
            map: vec![(0, crate::data::NOPOS)],
            ..Default::default()
        };
        if opts.path.is_empty() {
            return Ok(Some((Some(Vec::new()), t)));
        }
        let v = self.compile_text(fi, &t, None)?;
        let mut ls = Vec::new();
        for l in &opts.path {
            ls.extend(self.label(v, l)?);
        }
        Ok(Some((Some(ls), t)))
    }

    /// The error of decoding data file `path` (file `fi`).
    pub(crate) fn decode_error(&self, path: &str, fi: usize, e: &cuecue_encoding::Error) -> Error {
        let name = match &self.os_root {
            Some(r) if path != "-" => format!("{r}/{}", path.trim_start_matches("./")),
            _ => path.to_owned(),
        };
        let mut d = Diagnostic {
            path: String::new(),
            msg: e.cue_message(&name),
            positions: Vec::new(),
            help: None,
            incomplete: false,
            primary: true,
        };
        if let cuecue_encoding::Location::Value(lc) = e.location {
            d.positions.push(format!(
                "{}:{}:{}",
                self.sources().files[fi].display,
                lc.line,
                lc.col
            ));
        } else if e.location == cuecue_encoding::Location::Span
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
    }

    /// Rewrites a document read with the protobuf JSON interpretation against `schema` (Go's
    /// `jsonpb.Decoder.RewriteFile`), whose path is `path`.
    fn pb_rewrite(
        &mut self,
        schema: Value,
        path: &str,
        node: &mut crate::jsonpb::Node<'_, '_>,
        fi: usize,
    ) -> Result<(), Error> {
        let mut r = crate::jsonpb::Rewriter {
            ctx: self,
            file: u32::try_from(fi).unwrap_or(u32::MAX),
            errs: Vec::new(),
        };
        r.rewrite_file(schema, path, node);
        if r.errs.is_empty() {
            Ok(())
        } else {
            Err(Error {
                diagnostics: r.errs,
            })
        }
    }

    /// Go's `placeOrphans` rewrite: `instance.LookupPath(labels)` (its elements with
    /// `--list`), if it exists, is the schema.
    fn pb_placed(
        &mut self,
        instance: Value,
        labels: &[crate::data::Label],
        list: bool,
        node: &mut crate::jsonpb::Node<'_, '_>,
        fi: usize,
    ) -> Result<(), Error> {
        let mut v = instance;
        for l in labels {
            let Some(x) = crate::jsonpb::regular_field(self, v, &l.name) else {
                return Ok(());
            };
            v = x;
        }
        let mut path = self.path_string(v);
        if list {
            let Some(x) = self.any_element(v) else {
                return Ok(());
            };
            v = x;
            path = crate::jsonpb::join(&path, "[_]");
        }
        self.pb_rewrite(v, &path, node, fi)
    }

    /// Evaluates `-l` label expression `l` in `scope` to labels: one for an expression, one
    /// per element of a full path (`a: "\(b)":`, identifiers taken literally).
    pub(crate) fn label(
        &mut self,
        scope: Value,
        l: &str,
    ) -> Result<Vec<crate::data::Label>, Error> {
        if l.trim_end().ends_with(':') {
            let mut out = Vec::new();
            for part in split_path(l) {
                let part = part.trim();
                if crate::data::is_ident(part) {
                    out.push(crate::data::Label {
                        name: part.to_owned(),
                        ident: true,
                    });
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
        match &self.export(v) {
            Ok(cuecue_eval::Exported::String(_)) if !self.is_label(v) => Err(Error::msg(format!(
                "expression is not a valid label: {}",
                l.trim()
            ))),
            Ok(cuecue_eval::Exported::String(s)) => Ok(vec![crate::data::Label {
                name: s.clone(),
                ident: false,
            }]),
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

    /// A file of the runtime by index: the loader's path of a loaded file, else the name it
    /// is shown as.
    pub(crate) fn file_path(&self, file: u32) -> String {
        self.sources()
            .files
            .get(file as usize)
            .map_or_else(String::new, |f| f.key.clone())
    }

    pub(crate) fn syntax_file(&self, file: u32) -> Option<(&str, &str, &cuecue_syntax::Ast)> {
        let f = self.sources().files.get(file as usize)?;
        match f.syntax.as_ref()? {
            Syntax::Package(inst, i) => {
                let input = inst.files.get(*i)?;
                Some((&input.path, &input.src, &input.parsed.ast))
            }
            Syntax::Direct(ast, text) => Some((&f.key, text, ast)),
        }
    }

    fn register_instance(&mut self, id: PkgId, base: usize, inst: Arc<Instance>) {
        for i in 0..inst.files.len() {
            self.sources_mut().files[base + i].syntax = Some(Syntax::Package(inst.clone(), i));
        }
        self.sources_mut().instances.insert(id, inst);
    }

    pub(crate) fn file_count(&self) -> usize {
        self.sources().files.len()
    }

    /// Registers a file the loader read from `path`; returns its index.
    pub(crate) fn add_loaded_file(&mut self, path: &str, src: &str) -> usize {
        self.push_file(SrcFile {
            schema_heads: None,
            syntax: None,
            key: path.to_owned(),
            loaded: true,
            display: self.display(path),
            map: SourceMap::new(src),
            remap: Vec::new(),
        });
        self.file_count() - 1
    }

    fn push_file(&mut self, file: SrcFile) {
        self.rt.set_file_name(
            u32::try_from(self.file_count()).unwrap_or(u32::MAX),
            file.sort_name(),
        );
        self.sources_mut().files.push(file);
    }

    /// Registers a source file for positions; returns its index.
    fn add_file(
        &mut self,
        display: String,
        src: impl AsRef<[u8]>,
        remap: Vec<(u32, u32)>,
    ) -> Result<usize, Error> {
        self.check_running()?;
        self.push_file(SrcFile {
            schema_heads: None,
            syntax: None,
            key: display.clone(),
            loaded: false,
            display,
            map: SourceMap::from_bytes(src.as_ref()),
            remap,
        });
        Ok(self.file_count() - 1)
    }

    /// Compiles generated CUE text whose positions map back to file `real`, as its own
    /// package; hidden labels in it are scoped to package `scope`, else to it.
    fn compile_text(
        &mut self,
        real: usize,
        t: &crate::data::Text,
        scope: Option<&str>,
    ) -> Result<Value, Error> {
        self.check_running()?;
        if !t.imports.is_empty() {
            let mut all = crate::data::Text::default();
            all.text.push_str("import (\n");
            for i in &t.imports {
                all.text.push_str(i);
                all.text.push('\n');
            }
            all.text.push_str(")\n");
            all.map.push((0, crate::data::NOPOS));
            all.embedded_document = t.embedded_document;
            all.append(&crate::data::Text {
                text: t.text.clone(),
                map: t.map.clone(),
                floats: t.floats.clone(),
                imports: Vec::new(),
                embedded_document: false,
            });
            return self.compile_text(real, &all, scope);
        }
        let fi = self.file_count();
        let f = &self.sources().files[real];
        self.push_file(SrcFile {
            schema_heads: f.schema_heads.clone(),
            syntax: None,
            display: f.display.clone(),
            key: f.key.clone(),
            loaded: f.loaded,
            map: f.map.clone(),
            remap: t.map.clone(),
        });
        let mut parsed = Self::parse_source(fi, &t.text);
        parsed.ast.embedded_document = t.embedded_document;
        parsed.ast.mark_float_literals(&t.floats);
        self.build_parsed_file(fi, &t.text, parsed, SourceMode::Data(scope))
    }

    /// Compiles in-memory CUE source as its own anonymous package, such as CUE converted
    /// from a JSON Schema. Positions in it show as `display` (a path relative to the
    /// directory of [`Context::set_dir`], like `./schema.json`). Standard library imports
    /// resolve; other imports do not.
    pub fn compile_source(&mut self, display: &str, src: &str) -> Result<Value, Error> {
        let fi = self.add_file(display.to_owned(), src, vec![(0, 0)])?;
        self.compile_file(fi, src, SourceMode::Data(None))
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
        let fi = self.add_file(display.to_owned(), orig, map.to_vec())?;
        self.compile_file(fi, src, SourceMode::Data(None))
    }

    /// Compile one CUE file with Go's `Scope`, `ImportPath` and `InferBuiltins`
    /// options. The name is used verbatim in diagnostics. Imports resolve
    /// against the context's builtin packages.
    pub fn compile_str_with(
        &mut self,
        name: &str,
        src: &str,
        options: CompileOptions<'_>,
    ) -> Result<Value, Error> {
        let fi = self.add_file(name.to_owned(), src, vec![(0, 0)])?;
        self.compile_file(fi, src, SourceMode::Cue(options))
    }

    /// Compile raw CUE source bytes. Diagnostics use byte offsets in the
    /// original input, including malformed UTF-8 and byte order marks.
    pub fn compile_bytes(
        &mut self,
        name: &str,
        src: &[u8],
        options: CompileOptions<'_>,
    ) -> Result<Value, Error> {
        let fi = self.add_file(name.to_owned(), src, vec![(0, 0)])?;
        let file = u32::try_from(fi).unwrap_or(u32::MAX);
        let (text, parsed) = cuecue_syntax::parse_file_bytes_with(
            src,
            cuecue_syntax::FileId(file),
            &cuecue_syntax::ParseOptions::default().with_node_comments(),
        )
        .map_err(|ds| self.parse_errors(file, &ds))?;
        self.build_parsed_file(fi, text, parsed, SourceMode::Cue(options))
    }

    fn scope_chain(&self, mut current: Option<Value>) -> Vec<VertexId> {
        let mut scopes = Vec::new();
        while let Some(v) = current {
            scopes.push(v.vertex(self.id));
            current = self.parent(v);
        }
        scopes.reverse();
        scopes
    }

    fn compile_file(
        &mut self,
        fi: usize,
        text: &str,
        mode: SourceMode<'_>,
    ) -> Result<Value, Error> {
        self.build_parsed_file(fi, text, Self::parse_source(fi, text), mode)
    }

    fn parse_source(fi: usize, text: &str) -> cuecue_syntax::ParseResult {
        let file = u32::try_from(fi).unwrap_or(u32::MAX);
        cuecue_syntax::parse_file_with(
            text,
            cuecue_syntax::FileId(file),
            &cuecue_syntax::ParseOptions::default().with_node_comments(),
        )
    }

    /// Build a parsed CUE file without parsing its source again. Supply the
    /// original source so that literal spans and diagnostics retain their offsets.
    pub fn build_file(
        &mut self,
        name: &str,
        src: &str,
        parsed: cuecue_syntax::ParseResult,
        options: CompileOptions<'_>,
    ) -> Result<Value, Error> {
        let fi = self.add_file(name.to_owned(), src, vec![(0, 0)])?;
        self.build_parsed_file(fi, src, parsed, SourceMode::Cue(options))
    }

    fn parse_errors(&self, file: u32, diagnostics: &[cuecue_syntax::Diagnostic]) -> Error {
        Error {
            diagnostics: diagnostics
                .iter()
                .map(|d| Diagnostic {
                    path: String::new(),
                    msg: d.message.clone(),
                    positions: self.positions(&[Pos {
                        file,
                        offset: d.span.start,
                    }]),
                    help: None,
                    incomplete: false,
                    primary: true,
                })
                .collect(),
        }
    }

    fn build_parsed_file(
        &mut self,
        fi: usize,
        text: &str,
        parsed: cuecue_syntax::ParseResult,
        mode: SourceMode<'_>,
    ) -> Result<Value, Error> {
        let file = u32::try_from(fi).unwrap_or(u32::MAX);
        if !parsed.is_ok() {
            return Err(self.parse_errors(file, &parsed.diagnostics));
        }
        self.anon += 1;
        let key = format!("data:{}", self.anon);
        let id = self.rt.declare_package(&key);
        let mut instance = None;
        let mut direct = None;
        let (ast, scope) = match mode {
            SourceMode::Data(scope) => {
                let data = direct.insert(Arc::new(parsed.ast));
                (&**data, scope.unwrap_or(&key))
            }
            SourceMode::Cue(opts) => {
                let scopes = self.scope_chain(opts.scope);
                self.rt
                    .set_package_context(id, &scopes, opts.infer_builtins);
                let inst = instance.insert(Instance::from_parsed(
                    self.sources().files[fi].key.clone(),
                    text.to_owned(),
                    parsed,
                    opts.import_path,
                ));
                (&inst.files[0].parsed.ast, inst.id.as_str())
            }
        };
        let srcs = [SourceFile {
            file,
            ast,
            src: text,
        }];
        // Standard library imports (generated files import e.g. `strings`).
        let mut map: HashMap<String, PkgId> = HashMap::new();
        for spec in &ast[ast.file.imports] {
            if let Some(path) = cuecue_syntax::scope::go_unquote(spec.path.text(text))
                && let Some(p) = self.rt.builtin_package(&path)
            {
                map.insert(path, p);
            }
        }
        // Standalone files use the current language version, independently
        // of any module loaded earlier in this context.
        self.rt.set_data_mode(true);
        let mut errs = self
            .rt
            .compile_package(id, scope, &srcs, &|p| map.get(p).copied());
        self.rt.set_data_mode(false);
        if !errs.is_empty() {
            errs.sort_by(|a, b| {
                (a.pos.offset, &a.path, &a.msg).cmp(&(b.pos.offset, &b.path, &b.msg))
            });
            return Err(self.compile_errors(&errs));
        }
        if let Some(inst) = instance {
            self.register_instance(id, fi, Arc::new(inst));
        } else if let Some(ast) = direct {
            self.sources_mut().files[fi].syntax = Some(Syntax::Direct(ast, text.into()));
        }
        Ok(self.id.value(self.rt.root(id)))
    }

    /// Build a single parsed expression, as returned by [`crate::syntax::parse_expr`].
    /// Unlike a file, an expression does not create a package instance.
    pub fn build_expr(
        &mut self,
        name: &str,
        src: &str,
        parsed: cuecue_syntax::ParseResult,
        options: CompileOptions<'_>,
    ) -> Result<Value, Error> {
        if !parsed.is_ok() {
            let fi = self.add_file(name.to_owned(), src, vec![(0, 0)])?;
            return Err(
                self.parse_errors(u32::try_from(fi).unwrap_or(u32::MAX), &parsed.diagnostics)
            );
        }
        let [cuecue_syntax::Decl::Embed(expr)] = &parsed.ast[parsed.ast.file.decls] else {
            return Err(Error::msg("not an expression"));
        };
        let expr = *expr;
        self.build_expr_node(name, src, parsed.ast, expr, options)
    }

    /// Compile an expression selected from a larger syntax tree. The enclosing
    /// declarations do not supply a scope. Use [`CompileOptions::scope`] for that.
    pub fn build_expr_node(
        &mut self,
        name: &str,
        src: &str,
        ast: cuecue_syntax::Ast,
        expr: cuecue_syntax::ExprId,
        options: CompileOptions<'_>,
    ) -> Result<Value, Error> {
        let fi = self.add_file(name.to_owned(), src, vec![(0, 0)])?;
        let file = u32::try_from(fi).unwrap_or(u32::MAX);
        let scopes = self.scope_chain(options.scope);
        let pkg = if options.import_path.is_empty() {
            "_"
        } else {
            options.import_path
        };
        let source = SourceFile {
            file,
            ast: &ast,
            src,
        };
        self.rt.set_data_mode(true);
        let result = self
            .rt
            .build_expression(&scopes, source, expr, pkg, options.infer_builtins);
        self.rt.set_data_mode(false);
        let value = result.map_err(|errs| self.compile_errors(&errs))?;
        self.sources_mut().files[fi].syntax = Some(Syntax::Direct(Arc::new(ast), src.into()));
        Ok(self.id.value(value))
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
        self.expression_in(scope, expr, display, true)
    }

    fn expression_in(
        &mut self,
        scope: Value,
        expr: &str,
        display: &str,
        infer_imports: bool,
    ) -> Result<Value, Error> {
        let fi = self.add_file(display.into(), expr, vec![(0, 0)])?;
        let file = u32::try_from(fi).unwrap_or(u32::MAX);
        // It must be one expression: a file of a single embedded declaration, at the language
        // version of the instance loaded last (`--language-version`), as Go parses flag
        // expressions.
        let mut popts = cuecue_syntax::ParseOptions::default().with_node_comments();
        if !self.rt.language_version().is_empty() {
            popts = popts.with_version(self.rt.language_version());
        }
        let p = cuecue_syntax::parse_file_with(expr, cuecue_syntax::FileId(file), &popts);
        let err = |this: &Self, msg: String, offset: u32| Error {
            diagnostics: vec![Diagnostic {
                path: String::new(),
                msg,
                positions: this.positions(&[Pos { file, offset }]),
                help: None,
                incomplete: false,
                primary: true,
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
        let scopes = self.scope_chain(Some(scope));
        let source = SourceFile {
            file,
            ast: &p.ast,
            src: expr,
        };
        let value = self
            .rt
            .scoped_expression(&scopes, source, infer_imports)
            .map_err(|errs| self.compile_errors(&errs))?;
        self.sources_mut().files[fi].syntax = Some(Syntax::Direct(Arc::new(p.ast), expr.into()));
        Ok(self.id.value(value))
    }

    /// Compile an expression at the longest existing prefix of the path,
    /// then fill that path. Names can refer to fields in enclosing scopes.
    pub fn fill_expr(
        &mut self,
        base: Value,
        path: &[crate::Selector<'_>],
        expr: &str,
    ) -> Result<Value, Error> {
        let mut scope = base;
        for &sel in path {
            let Some(v) = self.lookup_path(scope, &[sel]) else {
                break;
            };
            scope = v;
        }
        let value = self.expression_in(scope, expr, "--expression", false)?;
        self.fill_path(base, path, value)
    }

    /// Unify `base` with `value` at a path, leaving both inputs unchanged.
    /// Both values must belong to this context. An empty path unifies the
    /// values directly. A wildcard constrains all matching fields or elements.
    ///
    /// # Errors
    ///
    /// An invalid selector returns an error. As with [`Context::unify`],
    /// conflicts are part of the resulting value.
    pub fn fill_path(
        &mut self,
        base: Value,
        path: &[crate::Selector<'_>],
        value: Value,
    ) -> Result<Value, Error> {
        self.rt
            .fill_path(base.vertex(self.id), path, value.vertex(self.id))
            .map(|id| self.id.value(id))
            .map_err(Error::msg)
    }

    /// Bring a value from another context into this one. The result retains
    /// constraints, references and source locations after the source is dropped.
    /// Use the result with methods such as [`Context::unify`] and [`Context::fill_path`].
    ///
    /// # Panics
    /// If `value` does not belong to `source`.
    pub fn import_value(&mut self, source: &Context, value: Value) -> Value {
        self.import_values(source, &[value])[0]
    }

    /// Import values together to retain shared references between them.
    /// If cancellation or a resource limit stops the transfer, all results
    /// contain the same error. Use [`Context::fresh`] to start a new job.
    ///
    /// # Panics
    /// If any value does not belong to `source` or the file index overflows.
    pub fn import_values(&mut self, source: &Context, values: &[Value]) -> Vec<Value> {
        let mut roots = Vec::new();
        let mut ends = Vec::with_capacity(values.len());
        for &v in values {
            let start = roots.len();
            let mut current = Some(v);
            while let Some(node) = current {
                roots.push(node.vertex(source.id));
                current = source.linked_parent(node);
            }
            roots[start..].reverse();
            ends.push(roots.len());
        }
        let imported = self.rt.import_values(
            &source.rt,
            &roots,
            self.file_count().try_into().expect("too many files"),
        );
        // A stopped batch has no parent links. Rebuilding them would make
        // the error its own parent at each selector through an alias.
        if let Some(error) = imported.error {
            return vec![self.id.value(error); values.len()];
        }
        for (old, new) in imported.packages {
            if let Some(instance) = source.sources().instances.get(&old) {
                self.sources_mut().instances.insert(new, instance.clone());
            }
        }
        self.sources_mut().files.extend(
            imported
                .files
                .into_iter()
                .map(|file| source.sources().files[file as usize].clone()),
        );
        let mut start = 0;
        ends.into_iter()
            .map(|end| {
                let chain = &imported.roots[start..end];
                start = end;
                chain[1..]
                    .iter()
                    .fold(self.id.value(chain[0]), |parent, &child| {
                        self.child(parent, child)
                    })
            })
            .collect()
    }

    /// Unify at the first nonzero value's path. An empty input returns the zero value.
    pub fn unify(&mut self, values: &[Value]) -> Value {
        let parent = values
            .iter()
            .find(|v| !self.rt.is_zero(v.vertex(self.id)))
            .and_then(|v| v.parent);
        let vertex = self.rt.unify(values.iter().map(|v| {
            v.vertex(self.id);
            &v.vertex
        }));
        Value {
            vertex,
            parent,
            context: self.id,
        }
    }

    /// Unify two open operands and check the resulting fields against `accept`.
    ///
    /// # Panics
    /// If both operands are nonzero and `accept` is the zero value.
    pub fn unify_accept(&mut self, v: Value, w: Value, accept: Value) -> Value {
        let (id, origin) = self.rt.unify_accept_with_origin(
            v.vertex(self.id),
            w.vertex(self.id),
            accept.vertex(self.id),
        );
        let parent = if origin == v.vertex(self.id) {
            v.parent
        } else if origin == w.vertex(self.id) {
            w.parent
        } else {
            accept.parent
        };
        Value {
            parent,
            ..self.id.value(id)
        }
    }

    /// `v` unified with `w`, keeping the path of `v` (Go's `Value.Unify`).
    pub fn unify_at(&mut self, v: Value, w: Value) -> Value {
        self.unify(&[v, w])
    }

    fn compile_errors(&self, errs: &[cuecue_eval::CompileError]) -> Error {
        Error {
            diagnostics: errs
                .iter()
                .map(|e| Diagnostic {
                    path: e.path.clone(),
                    msg: match e.prev {
                        Some(p) => format!(
                            "{}\n\tprevious declaration at {}",
                            e.msg,
                            self.positions(&[p]).concat()
                        ),
                        None => e.msg.clone(),
                    },
                    positions: self.positions(&[e.pos]),
                    help: None,
                    incomplete: false,
                    primary: true,
                })
                .collect(),
        }
    }

    /// Construct a list from values in this context, as in Go's `Context.NewList`.
    /// Elements retain their constraints, defaults and references.
    pub fn new_list(&mut self, values: &[Value]) -> Value {
        self.id
            .value(self.rt.new_list(values.iter().map(|v| v.vertex(self.id))))
    }

    /// Loads a single file from memory. Diagnostics use loader-relative paths.
    /// Use [`Context::compile_str_with`] to preserve the filename verbatim.
    pub fn compile_str(&mut self, name: &str, src: &str) -> Result<Value, Error> {
        let fs: cuecue_load::MemFs = [(name.to_owned(), src.to_owned())].into_iter().collect();
        let v = self.load(&fs, "", &[name.to_owned()])?;
        v.into_iter()
            .next()
            .ok_or_else(|| Error::msg("no instance"))
    }

    /// The regular field `name` of `v` (Go's `LookupPath(MakePath(Str(name)))`), if it
    /// exists.
    pub fn lookup_field(&mut self, v: Value, name: &str) -> Option<Value> {
        self.lookup_path(v, &[crate::Selector::Field(name)])
    }

    /// Where the field at dotted `path` (`a.b`, `a.b[0]`) below `v` is declared, as `cue`
    /// prints positions (`./x.cue:2:9`); for encoders that report errors by path.
    pub fn position(&mut self, v: Value, path: &str) -> Option<String> {
        let x = self.lookup(v, path)?;
        let p = self.rt.label_position(x.vertex(self.id))?;
        self.positions(&[p]).into_iter().next()
    }

    /// Export data for a JSON encoder that supplies its own formatting.
    pub fn export_json_data(&mut self, v: Value) -> Result<Exported, Error> {
        self.rt
            .engine()
            .export_json_data(v.vertex(self.id))
            .map_err(|errs| self.error(errs))
    }

    /// Export data for a YAML encoder that supplies its own formatting.
    pub fn export_yaml_data(&mut self, v: Value) -> Result<Exported, Error> {
        self.rt
            .engine()
            .export_yaml_data(v.vertex(self.id))
            .map_err(|errs| self.error(errs))
    }

    /// Exports a value as data (bytes stay bytes), for encoders other than JSON.
    pub fn export(&mut self, v: Value) -> Result<Exported, Error> {
        self.rt
            .engine()
            .export(v.vertex(self.id))
            .map_err(|errs| self.error(errs))
    }

    /// Export the whole value or the requested paths. A missing path is
    /// an error even in lenient mode. Use [`Self::exists`] to test presence.
    pub fn export_with_options(
        &mut self,
        v: Value,
        options: &ExportOptions<'_>,
    ) -> Result<Exported, Error> {
        let export = |ctx: &mut Self, value: Value| {
            if options.lenient {
                ctx.rt
                    .engine()
                    .export_lenient(value.vertex(ctx.id))
                    .map_err(|errs| ctx.error(errs))
            } else {
                ctx.export(value)
            }
        };
        if options.paths.is_empty() {
            return export(self, v);
        }
        let mut fields = Vec::with_capacity(options.paths.len());
        for path in options.paths {
            if let Some(err) = path.error() {
                return Err(err);
            }
            let key = path.to_string();
            if fields.iter().any(|(name, _)| name == &key) {
                continue;
            }
            let selected = self.lookup_path_value(v, &path.selectors());
            let data = if self.exists(selected) {
                export(self, selected)?
            } else {
                self.export(selected)?
            };
            fields.push((key, data));
        }
        Ok(Exported::Struct(fields))
    }

    /// Whether `v` itself evaluated to an error that is not incomplete (Go's `Bottom` that
    /// `IsConcrete` accepts).
    pub(crate) fn is_error(&mut self, v: Value) -> bool {
        self.rt
            .own_error(v.vertex(self.id))
            .is_some_and(|(_, incomplete)| !incomplete)
    }

    /// The message of the error `v` evaluated to.
    pub(crate) fn error_message(&mut self, v: Value) -> String {
        self.rt
            .own_error(v.vertex(self.id))
            .map_or_else(String::new, |(m, _)| m)
    }

    /// `v.Syntax(cue.Final())`: `v` as a CUE expression, defaults taken and definitions,
    /// optional and hidden fields left out.
    pub(crate) fn final_syntax(&mut self, v: Value) -> String {
        let o = crate::PrintOptions {
            definitions: false,
            optional: false,
            hidden: false,
            docs: false,
            attributes: false,
            ..Default::default()
        };
        if let Ok(e) = self.export(v) {
            let mut out = String::new();
            exported_cue(&mut out, &e);
            return out;
        }
        let s = self.print(v, &o);
        let s = s.trim_end();
        if self.list_info(v).is_none() && self.incomplete_kind(v) == cuecue_eval::Kind::STRUCT {
            format!("{{\n{s}\n}}")
        } else {
            s.to_owned()
        }
    }

    /// The YAML tags (`@yaml(,tag="!T")`) of exported value `e` of `v`: per tagged node, its
    /// path of child indices into `e` (struct entries, list elements) and the tag. A field
    /// attribute beats declaration attributes of its value; two different tags on one node are
    /// an error (Go's `extractYAMLTag`).
    pub fn yaml_tags(
        &mut self,
        v: Value,
        e: &Exported,
    ) -> Result<Vec<(Vec<usize>, String)>, Error> {
        Ok(self
            .yaml_metadata(v, e)?
            .into_iter()
            .filter_map(|(path, meta)| Some((path, meta.tag?)))
            .collect())
    }

    /// Tags and literal spellings indexed by child paths into the exported document.
    /// The YAML encoders preserve literal text in list elements.
    pub fn yaml_metadata(
        &mut self,
        v: Value,
        e: &Exported,
    ) -> Result<Vec<(Vec<usize>, YamlMetadata)>, Error> {
        cuecue_pkg::encoding::yaml::yaml_metadata(&mut self.rt, v.vertex(self.id), e, None).map_err(
            |err| Error {
                diagnostics: vec![Diagnostic {
                    path: String::new(),
                    msg: err.msg,
                    positions: self.positions(&err.pos),
                    help: None,
                    incomplete: false,
                    primary: true,
                }],
            },
        )
    }

    /// `v` in protocol buffers text format (Go's `textproto.Encoder`), placed at `labels`
    /// (`cue`'s `-l`): its regular concrete fields, with `@protobuf` names, enum names and
    /// map entries.
    ///
    /// # Errors
    ///
    /// A value with no textproto form, such as `null`.
    pub fn textproto(&mut self, v: Value, labels: &[String]) -> Result<String, Error> {
        crate::textproto::encode(self, v, labels).map_err(|diagnostics| Error { diagnostics })
    }

    /// Exports a value as compact JSON (`cue export --out json`).
    pub fn export_json(&mut self, v: Value) -> Result<String, Error> {
        self.rt
            .export_json(v.vertex(self.id))
            .map_err(|errs| self.error(errs))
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
        // A missing primary position must not promote the first input
        // position. Go sorts all inputs by file and offset in that case.
        let primary = b.primary
            && b.pos.first().is_some_and(|p| {
                self.sources()
                    .files
                    .get(p.file as usize)
                    .is_none_or(|f| f.source_offset(p.offset).is_some())
            });
        out.push(Diagnostic {
            path: path.to_owned(),
            msg: b.msg.clone(),
            positions: self.positions_from(&b.pos, primary),
            help: b.suggestion().map(|name| format!("Did you mean {name}?")),
            incomplete: b.is_incomplete(),
            primary,
        });
        for c in &b.children {
            // A listed error keeps the path of the field it occurred in.
            match &c.path {
                Some(p) => self.push_bottom(out, &self.rt.path_string(p), c),
                None => self.push_bottom(out, path, c),
            }
        }
    }

    pub(crate) fn positions(&self, ps: &[Pos]) -> Vec<String> {
        self.positions_from(ps, false)
    }

    /// Go's errors.Positions: the primary position (if any) first, the others sorted by file
    /// name and offset.
    pub(crate) fn positions_from(&self, ps: &[Pos], primary: bool) -> Vec<String> {
        // Go's token.Pos.Compare: absolute file names first (the configuration's files are
        // keyed so), then by file name and offset.
        let mut v: Vec<(bool, String, u32, String)> = ps
            .iter()
            .filter_map(|p| {
                let Some(f) = self.sources().files.get(p.file as usize) else {
                    // Go names the file of a builtin package by its import path, and that of
                    // data a builtin decoded as the builtin does ("json", or none).
                    let (path, src) = self
                        .rt
                        .builtin_source(p.file)
                        .or_else(|| self.rt.decoded_source(p.file))?;
                    let lc = SourceMap::new(src).line_col(p.offset);
                    let sep = if path.is_empty() { "" } else { ":" };
                    return Some((
                        true,
                        path.to_owned(),
                        p.offset,
                        format!("{path}{sep}{}:{}", lc.line, lc.col),
                    ));
                };
                let off = f.source_offset(p.offset)?;
                let lc = f.map.line_col(off);
                Some((
                    false,
                    f.sort_name(),
                    off,
                    format!("{}:{}:{}", f.display, lc.line, lc.col),
                ))
            })
            .collect();
        let from = usize::from(primary && !v.is_empty());
        v[from..].sort();
        let mut out: Vec<String> = Vec::with_capacity(v.len());
        for (_, _, _, s) in v {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    /// Builds the files of `inst` in the scope of `scope`, unified with it (Go's
    /// `Instance.Build`, as `cue cmd` builds tool files on the package): identifiers its
    /// files do not declare may refer to the fields of `scope`. Data files of `inst` are
    /// not used.
    pub fn build_in(&mut self, inst: &Instance, scope: Value) -> Result<Value, Error> {
        self.check_running()?;
        let id = self.compile_instance(
            Arc::new(inst.clone()),
            None,
            Some(scope),
            CompileOptions::default(),
            &inst.import_fingerprints(),
        )?;
        Ok(self.id.value(self.rt.root(id)))
    }

    /// The unification of the regular fields of `values`, without definitions, hidden
    /// fields or closedness (Go's `cue.Merge` of instances).
    pub fn merge(&mut self, values: &[Value]) -> Value {
        let ids: Vec<_> = values.iter().map(|v| v.vertex(self.id)).collect();
        self.id.value(self.rt.merge(&ids))
    }

    fn compile_import(
        &mut self,
        dep: &Arc<Instance>,
        options: CompileOptions<'_>,
        hashes: &ImportFingerprints<'_>,
    ) -> Result<PkgId, Error> {
        let key = ImportKey {
            package: dep.key(),
            module: dep
                .module
                .as_ref()
                .map(|m| m.resolved_module.as_ref().unwrap_or(&m.path).clone()),
            dir: self.dir.clone(),
            fingerprint: hashes
                .get(dep)
                .expect("import reachable from the build root"),
            scope: options.scope,
            infer_builtins: options.infer_builtins,
            import_path: options.import_path.to_owned(),
        };
        if let Some(&id) = self.pkgs.get(&key) {
            return Ok(id);
        }
        // The loader rejects cycles. Only publish an import after all its files
        // and dependencies have compiled successfully.
        let id =
            self.compile_instance(Arc::clone(dep), Some(&key.package), None, options, hashes)?;
        Arc::make_mut(&mut self.pkgs).insert(key, id);
        Ok(id)
    }

    fn check_instance_files(&self, inst: &Instance) -> Result<(), Error> {
        let mut diags = Vec::new();
        for f in inst
            .files
            .iter()
            .filter(|f| !f.parsed.diagnostics.is_empty())
        {
            let map = SourceMap::new(&f.src);
            let name = self.display(&f.path);
            for d in &f.parsed.diagnostics {
                let pos = map.line_col(d.span.start);
                diags.push(Diagnostic {
                    path: String::new(),
                    msg: d.message.clone(),
                    positions: vec![format!("{name}:{}:{}", pos.line, pos.col)],
                    help: None,
                    incomplete: false,
                    primary: true,
                });
            }
        }
        if !diags.is_empty() {
            return Err(Error { diagnostics: diags });
        }
        Ok(())
    }

    fn compile_instance(
        &mut self,
        mut inst: Arc<Instance>,
        key: Option<&str>,
        outer: Option<Value>,
        options: CompileOptions<'_>,
        hashes: &ImportFingerprints<'_>,
    ) -> Result<PkgId, Error> {
        if !options.import_path.is_empty() {
            Arc::make_mut(&mut inst).set_import_path(options.import_path);
        }
        let key = if let Some(k) = key {
            k.to_owned()
        } else {
            self.anon += 1;
            format!("main:{}", self.anon)
        };
        self.check_instance_files(&inst)?;
        let mut map: HashMap<String, PkgId> = HashMap::new();
        for f in &inst.files {
            for imp in &f.imports {
                if map.contains_key(imp) {
                    continue;
                }
                let pid = if let Some(p) = self.rt.builtin_package(imp) {
                    p
                } else if let Some(dep) = inst.import(imp) {
                    self.compile_import(dep, options, hashes)?
                } else if cuecue_load::is_builtin(imp) {
                    // An undefined builtin package, which compiling reports.
                    continue;
                } else {
                    return Err(Error::msg(format!("cannot find package \"{imp}\"")));
                };
                map.insert(imp.clone(), pid);
            }
        }
        self.imported_lets = self.rt.let_count();
        let base = u32::try_from(self.file_count()).unwrap_or(u32::MAX);
        for f in &inst.files {
            // Positions in converted schemas point into their source.
            let (src, remap) = match &f.origin {
                Some(origin) => (origin.source.as_ref(), origin.map.clone()),
                None => (f.src.as_str(), Vec::new()),
            };
            self.push_file(SrcFile {
                schema_heads: None,
                syntax: None,
                display: self.display(&f.path),
                key: f.path.clone(),
                loaded: true,
                map: SourceMap::new(src),
                remap,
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
        let parsed = self.parse_injections(&inst, base)?;
        let injections = injections(&parsed);
        // Go qualifies hidden fields with build.Instance.ID(). The cache key is
        // private to this context and can contain a filesystem path.
        let scope = inst.package_id();
        self.rt
            .set_language_version(inst.language_version.as_deref().unwrap_or(""));
        let id = self.rt.new_package(&key);
        if let Some(o) = outer {
            self.rt.set_package_scope(id, o.vertex(self.id));
        } else if options.scope.is_some() || options.infer_builtins {
            let scopes = self.scope_chain(options.scope);
            self.rt
                .set_package_context(id, &scopes, options.infer_builtins);
        }
        let errs =
            self.rt
                .compile_package_with(id, scope, &srcs, &|p| map.get(p).copied(), &injections);
        if !errs.is_empty() {
            return Err(self.compile_errors(&errs));
        }
        self.register_instance(id, base as usize, inst);
        for (_, _, _, file, input, text) in parsed {
            self.sources_mut().files[file as usize].syntax =
                Some(Syntax::Direct(Arc::new(input.ast), text.into()));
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
                let mut p = cuecue_syntax::parse_file(&text.text, cuecue_syntax::FileId(fi));
                p.ast.mark_float_literals(&text.floats);
                if let Some(d) = p.diagnostics.first() {
                    return Err(Error::msg(format!("injected value: {}", d.message)));
                }
                let file = base + u32::try_from(i).unwrap_or(0);
                parsed.push((file, inj.at, inj.decl, fi, p, text.text));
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
    ) -> Result<(usize, crate::data::Text), Error> {
        use cuecue_load::{Content, FileKind, Injected};
        let (labels, file) = match &inj.value {
            Injected::Data { labels, file } => (labels, file),
            // A `-t` value: Go's injected literals have no position.
            Injected::Cue(s) => {
                let fi = self.add_file(self.display(&f.path), s, vec![(0, crate::data::NOPOS)])?;
                return Ok((
                    fi,
                    crate::data::Text {
                        text: s.clone(),
                        ..Default::default()
                    },
                ));
            }
            _ => return Err(Error::msg("unsupported injected value")),
        };
        let mut t = crate::data::Text::default();
        for l in labels {
            t.text.push('{');
            crate::data::quote(&mut t.text, l);
            t.text.push_str(": ");
        }
        let src = match &file.content {
            Content::Text(s) => s.as_str(),
            Content::Bytes(_) => "",
            Content::Unread => {
                return Err(Error::msg(format!(
                    "embedded file {} has no loaded content",
                    file.path
                )));
            }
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
            // CUE source from the host's embed decoder: a file, built as a struct of its
            // declarations (Go's `BuildFile`, `internal.ToExpr`).
            (_, FileKind::Cue) => {
                t.text.push('{');
                t.text.push_str(src);
                t.text.push_str("\n}");
            }
            (_, FileKind::Text) => {
                t.map
                    .push((u32::try_from(t.text.len()).unwrap_or(u32::MAX), 0));
                crate::data::quote(&mut t.text, crate::data::strip_bom(src));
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
        let fi = self.add_file(display, shown, std::mem::take(&mut t.map))?;
        Ok((fi, t))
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

/// An exported value as CUE syntax.
fn exported_cue(out: &mut String, e: &Exported) {
    match e {
        Exported::Null => out.push_str("null"),
        Exported::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Exported::Num(n) => out.push_str(&n.to_cue()),
        Exported::String(s) => crate::data::quote(out, s),
        Exported::Bytes(b) => crate::data::quote_bytes(out, b),
        Exported::List(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                exported_cue(out, x);
            }
            out.push(']');
        }
        Exported::Struct(fs) => {
            out.push('{');
            for (i, (k, x)) in fs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                crate::data::quote(out, k);
                out.push_str(": ");
                exported_cue(out, x);
            }
            out.push('}');
        }
    }
}

/// The name Go gives a file when sorting positions: the absolute path of a loaded file
/// (the loader's paths are relative to the filesystem root, `var/x.cue`); standard input
/// stays `-`.
fn abs_key(path: &str) -> String {
    if path.starts_with('/') || path == "-" {
        path.to_owned()
    } else {
        format!("/{path}")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    fn import_files() -> cuecue_load::MemFs {
        let mut fs = cuecue_load::MemFs::new();
        fs.insert(
            "cue.mod/module.cue",
            "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"",
        );
        fs.insert(
            "root.cue",
            "package app\nimport \"example.org/app/middle\"\nimport \"example.org/app/leaf\"\nx: middle.x & leaf.x",
        );
        fs.insert(
            "middle/m.cue",
            "package middle\nimport \"example.org/app/leaf\"\nx: leaf.x",
        );
        fs.insert("leaf/l.cue", "package leaf\nx: 1");
        fs
    }

    #[test]
    fn import_cache_tracks_transitive_edits() {
        let mut fs = import_files();
        let mut ctx = super::Context::new();
        let args = [".".into()];
        let first = ctx.load(&fs, "", &args).unwrap()[0];
        let files = ctx.file_count();
        let same = ctx.load(&fs, "", &args).unwrap()[0];
        // The two branches share the leaf. An unchanged load compiles only the root.
        assert_eq!(files, 3);
        assert_eq!(ctx.file_count(), files + 1);
        fs.insert("leaf/l.cue", "package leaf\nx: 2");
        let changed = ctx.load(&fs, "", &args).unwrap()[0];
        assert_eq!(ctx.export_json(changed).unwrap(), r#"{"x":2}"#);
        assert_eq!(ctx.export_json(first).unwrap(), r#"{"x":1}"#);
        assert_eq!(ctx.export_json(same).unwrap(), r#"{"x":1}"#);
    }

    #[test]
    fn incremental_build_reuses_only_unchanged_imports() {
        let mut fs = import_files();
        let mut ctx = super::Context::new();
        let mut previous = None;
        for (n, files_added) in [(1, 3), (1, 1), (2, 3), (2, 1)] {
            fs.insert("leaf/l.cue", format!("package leaf\nlet N = {n}\nx: N"));
            let instance = cuecue_load::Loader::new(&fs, "")
                .load(&[".".into()])
                .unwrap()
                .remove(0);
            let before = ctx.file_count();
            let build = ctx.build_incremental(&instance, previous.as_ref()).unwrap();
            assert_eq!(ctx.file_count() - before, files_added);
            assert_eq!(
                ctx.export_json(build.value()).unwrap(),
                format!(r#"{{"x":{n}}}"#)
            );
            assert_eq!(ctx.rt.let_count(), 1);
            previous = Some(build);
        }
    }

    #[test]
    fn import_cache_tracks_host_edits_to_nested_instances() {
        let mut fs = import_files();
        fs.insert(
            "root.cue",
            "package app\nimport \"example.org/app/middle\"\nx: middle.x",
        );
        let mut root = cuecue_load::Loader::new(&fs, "")
            .load(&[".".into()])
            .unwrap()
            .remove(0);
        let mut ctx = super::Context::new();
        let original = ctx.build(&root).unwrap();
        let before = root.fingerprint();
        let middle = std::sync::Arc::make_mut(&mut root.imports[0].1);
        let leaf = std::sync::Arc::make_mut(&mut middle.imports[0].1);
        leaf.files[0] = cuecue_load::File::parse(
            "leaf/l.cue".into(),
            "package leaf\nx: 9".into(),
            leaf.language_version.clone(),
        );
        let edited = ctx.build(&root).unwrap();
        let mut fresh = super::Context::new();
        let expected = fresh.build(&root).unwrap();
        assert_eq!(
            ctx.export_json(edited).unwrap(),
            fresh.export_json(expected).unwrap()
        );
        assert_eq!(ctx.export_json(edited).unwrap(), r#"{"x":9}"#);
        assert_eq!(ctx.export_json(original).unwrap(), r#"{"x":1}"#);
        assert_ne!(before, root.fingerprint());
        let count = ctx.file_count();
        ctx.build(&root).unwrap();
        assert_eq!(ctx.file_count(), count + 1);
    }

    #[test]
    fn import_cache_scopes_hidden_fields_by_canonical_id() {
        let mut fs = import_files();
        fs.insert(
            "root.cue",
            r#"package app
import (
    a "example.org/app/leaf"
    b "example.org/app/leaf:leaf"
    c "example.org/app/leaf@v0"
)
x: (a.#Input & b.#Output).x
y: (a.#Input & c.#Output).x
"#,
        );
        fs.insert(
            "leaf/l.cue",
            "package leaf\n#Input: {_v: 7, ...}\n#Output: {_v: int, x: _v, ...}",
        );
        let mut ctx = super::Context::new();
        let root = ctx.load(&fs, "", &[".".into()]).unwrap()[0];
        let x = ctx.lookup(root, "x").unwrap();
        let y = ctx.lookup(root, "y").unwrap();
        assert_eq!(ctx.export_json(x).unwrap(), "7");
        // In the main module Go keeps an explicit major in build.Instance.ID().
        assert_eq!(ctx.format(y), "int");
        assert!(ctx.export_json(y).is_err());
    }

    #[test]
    fn import_cache_retries_failed_builds() {
        let mut fs = import_files();
        let mut ctx = super::Context::new();
        let args = [".".into()];
        fs.insert("leaf/l.cue", "package leaf\nx: missing");
        let first = ctx.load(&fs, "", &args).unwrap_err();
        assert!(first.to_string().contains("missing"));
        assert_eq!(ctx.load(&fs, "", &args).unwrap_err(), first);
        fs.insert("leaf/l.cue", "package leaf\nx: 3");
        let fixed = ctx.load(&fs, "", &args).unwrap()[0];
        assert_eq!(ctx.export_json(fixed).unwrap(), r#"{"x":3}"#);
    }

    #[test]
    fn reopening_an_import_keeps_the_first_reference_for_field_order() {
        let files = [
            (
                "cue.mod/module.cue",
                "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            (
                "schema/base.cue",
                "package schema\n#Base: {env?: {#Env}}\n#Env: {x?: int, ...}\n#Project: {#Base..., name!: string}\n",
            ),
            (
                "root.cue",
                "package app\nimport \"example.org/app/schema\"\nschema.#Base...\nenv: A: 1\n",
            ),
            ("sub/base.cue", "package app\nenv: B: 2\n"),
            (
                "sub/app/main.cue",
                "package app\nimport \"example.org/app/schema\"\nschema.#Project\nname: \"app\"\n",
            ),
        ];
        let fs: cuecue_load::MemFs = files
            .into_iter()
            .map(|(p, s)| (p.to_owned(), s.to_owned()))
            .collect();
        let mut ctx = super::Context::new();
        let v = ctx.load(&fs, "", &["./sub/app".into()]).unwrap()[0];
        // The optional x precedes A. B is in another file and sorts before x.
        assert_eq!(
            ctx.export_json(v).unwrap(),
            r#"{"env":{"B":2,"A":1},"name":"app"}"#
        );
    }

    #[test]
    fn diagnostic_imports_and_hidden_labels_use_package_paths() {
        let files = [
            (
                "cue.mod/module.cue",
                "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            (
                "schema/base.cue",
                "package schema\n#Base: [{_x: 1}]\n#Id: 2\n",
            ),
            (
                "root.cue",
                "package app\nimport s \"example.org/app/schema\"\nx: {v: s.#Id} & s.#Base\ny: {_x: 1} & []\n",
            ),
        ];
        let fs: cuecue_load::MemFs = files
            .into_iter()
            .map(|(p, s)| (p.to_owned(), s.to_owned()))
            .collect();
        let mut ctx = super::Context::new();
        let v = ctx.load(&fs, "", &[".".into()]).unwrap()[0];
        let err = ctx.export_json(v).unwrap_err();
        let msgs: Vec<_> = err.diagnostics.iter().map(|d| d.msg.as_str()).collect();
        assert_eq!(
            msgs,
            [
                r#"conflicting values {v:"example.org/app/schema".#Id} and [{_x(example.org/app/schema):1}] (mismatched types struct and list)"#,
                "conflicting values {_x(example.org/app@v0):1} and [] (mismatched types struct and list)",
            ]
        );
        assert_eq!(
            export_err("y: {_x: 1} & []")[0].0,
            "conflicting values {_x:1} and [] (mismatched types struct and list)"
        );
    }

    #[test]
    fn diagnostic_let_values_follow_declaration_order() {
        assert_eq!(
            export_err("x: {a: 1, let A = a, z: A + 1}\nz: x + 1")[0].0,
            "invalid operands {a:1,let A#1=1,z:2} and 1 to '+' (type struct and int)"
        );
        assert_eq!(
            export_err("x: {let X = self, v: X + 1, v: 4}")[0].0,
            "invalid operands {let X#1=_|_(x.X: structural cycle),v:_|_} and 1 to '+' (type struct and int)"
        );
    }

    #[test]
    fn let_aliases_keep_the_enclosing_scope_in_comprehensions() {
        let mut ctx = super::Context::new();
        let src = "a: {let X = self, let obj = X, b: {x: 2}, for k,v in obj.b {c: (k): v}}";
        let value = ctx.compile_str("x.cue", src).unwrap();
        assert_eq!(
            ctx.export_json(value).unwrap(),
            r#"{"a":{"b":{"x":2},"c":{"x":2}}}"#
        );
    }

    #[test]
    fn label_paths() {
        assert_eq!(
            super::split_path(r#"a: "x\(b: 1)y": c:"#),
            ["a", r#" "x\(b: 1)y""#, " c"]
        );
    }

    #[test]
    fn diagnostic_comments_on_parameter_fields() {
        let src =
            "@experiment(functions)\na: func(x: int & > 0 | *{a: 1, // hi\n b: 2}) -> int: x\n";
        let mut ctx = super::Context::new();
        for err in [
            ctx.compile_source("x.cue", src).unwrap_err(),
            ctx.compile_str("x.cue", src).unwrap_err(),
        ] {
            assert!(
                err.to_string()
                    .contains("write x: int&>0 = {<[l5// hi] a: 1>, b: 2} instead"),
                "{err}"
            );
        }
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

    fn export_diagnostics(src: &str) -> Vec<super::Diagnostic> {
        let mut ctx = super::Context::new();
        let v = ctx.compile_str("x.cue", src).unwrap();
        let mut err = ctx.export_json(v).unwrap_err();
        err.sanitize(std::path::Path::new("."));
        err.diagnostics
    }

    #[test]
    fn literal_conflicts_precede_disjunction_tasks() {
        for (src, path, msg) in [
            ("x: {a:1&2} & (2|3)", "x.a", "conflicting values 2 and 1"),
            (
                "x: {a:{b:1}&{b:2}} & (2|3)",
                "x.a.b",
                "conflicting values 2 and 1",
            ),
            (
                "x: {a:_|_} & (2|3)",
                "",
                "explicit error (_|_ literal) in source",
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(errors[0].path, path);
            assert_eq!(errors[0].msg, msg);
        }
        let errors = export_diagnostics("x: {a:(1+2)&5} & (2|3)");
        assert_eq!(errors[0].msg, "2 errors in empty disjunction:");
    }

    #[test]
    fn nested_disjuncts_inherit_a_closed_parent() {
        let errors = export_diagnostics(
            "#A:{a:int}\n#B:{b:int}\n#C:{x:#A|#B}\ny: (#C & {x:a:1}) & #D\n#D:{}",
        );
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert_eq!(errors[0].msg, "2 errors in empty disjunction:");
        assert_eq!(errors[1].path, "y.x.a");
        assert_eq!(errors[2].path, "y.x.b");
    }

    #[test]
    fn a_replayed_conflict_keeps_its_original_source() {
        let errors = export_diagnostics(
            r#"#T: "s"|"n"|"b"|"l"|"o"
#First: {kind: #T}
#Second: {kind: "s"|"n"|"b"}
#A: {kind:"s"}
#B: {kind:"s"}
#C: {kind:"s"}
#D: {kind:"s"}
#Expr: (#First & {kind:"s"}) | (#Second & {kind:"s"}) | #A | #B | #C | #D
#In: kind: #T
a: #In & {kind:"n"}
out: (string | #Expr) & a"#,
        );
        let source =
            |message: &str| errors.iter().find(|e| e.msg == message).unwrap().positions[0].as_str();
        assert_eq!(source(r#"conflicting values "b" and "n""#), "./x.cue:3:25");
        assert_eq!(source(r#"conflicting values "s" and "n""#), "./x.cue:6:11");
    }

    #[test]
    fn a_guard_can_start_its_own_disjunction() {
        let errors = export_diagnostics(
            r#"#One: {kind:"one", one:{}}
#Two: {kind:"two", two: optional?: string}
#Choice: #One | #Two
#App: {
    choice: {let X = self, #Choice & {
        if X.kind == "two" {
            two: {
                if X.two.optional == _|_ {optional:"set"}
            }
        }
        if X.kind == "never" {}
    }}
}
out: #App & {choice:two:{}}
val: out.choice"#,
        );
        assert_eq!(errors.len(), 4, "{errors:?}");
        assert_eq!(errors[0].positions, ["./x.cue:6:12"]);
        assert_eq!(errors[1].positions, ["./x.cue:6:12", "./x.cue:14:21"]);
        assert_eq!(errors[2].msg, "undefined field: kind");
        assert_eq!(errors[2].positions[0], "./x.cue:6:14");
        assert_eq!(errors[3].positions, ["./x.cue:8:20"]);
    }

    #[test]
    fn disjunct_combines_pending_errors_with_the_first_failed_field() {
        let errors = export_diagnostics("x: {a:1&2, _|_} | {d:3 & 4}");
        assert_eq!(errors.len(), 4, "{errors:?}");
        assert_eq!(errors[0].msg, "3 errors in empty disjunction:");
        assert_eq!(errors[1].path, "x.a");
        assert_eq!(errors[2].path, "x.d");
        assert_eq!(errors[3].msg, "explicit error (_|_ literal) in source");
    }

    #[test]
    fn an_earlier_lookup_can_expose_a_later_custom_error() {
        let errors = export_diagnostics(
            "#A:{a:int}\nx:{early?:later, B:#A & {b:1}, later:c:error(\"custom\")} | {d:3 & 4}",
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "x.later.c");
        assert_eq!(errors[0].msg, "custom");
        assert_eq!(
            errors[0].positions,
            ["./x.cue:2:40", "./x.cue:2:62", "./x.cue:2:66"]
        );
    }

    #[test]
    fn custom_error_inherits_the_severity_of_a_child_conflict() {
        let errors =
            export_diagnostics("x: {a:1, b:{v:1,w:1}, *{} | error(\"bad\")}\nx:b:#D\n#D:{}");
        assert_eq!(errors[0].msg, "3 errors in empty disjunction:");
        assert_eq!(errors[1].msg, "field not allowed");
        assert_eq!(errors[2].msg, "field not allowed");
        assert_eq!(errors[3].msg, "bad");
    }

    #[test]
    fn comprehension_fields_keep_scheduling_order() {
        for (clause, expected) in [
            ("if true {b:\"v\"}", r#"{b:"v",c:3,a:string} | {b:"v",c:3}"#),
            (
                "if true {if true {b:\"v\"}}",
                r#"{b:"v",c:3,a:string} | {b:"v",c:3}"#,
            ),
            ("if false {b:\"v\"}", "{c:3,a:string} | {b:string,c:3}"),
            (
                "if true {(\"b\"):\"v\"}",
                r#"{c:3,b:"v",a:string} | {c:3,b:"v"}"#,
            ),
        ] {
            let src = format!("x: {{{{a: string}}|{{b: string}}, {clause}, c:3 }}");
            let errors = export_diagnostics(&src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(
                errors[0].msg,
                format!("incomplete value {expected}"),
                "{src}"
            );
        }
    }

    #[test]
    fn comprehension_keeps_original_cycle_source() {
        for name in ["list", "#list"] {
            let src = format!("{name}: {{tail: {name}, if tail != null {{sum: tail.sum}}}}");
            let errors = export_diagnostics(&src);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].path, format!("{name}.tail"));
            assert_eq!(errors[0].msg, "structural cycle");
            assert_eq!(errors[0].positions, Vec::<String>::new());
        }
        let errors = export_diagnostics("a: b: c: {a}.b");
        assert_eq!(errors[0].positions, ["./x.cue:1:10"]);
    }

    #[test]
    fn comprehension_waits_for_dynamic_key() {
        for (src, position) in [
            ("a: {out: (x): 1, x: {x.q}}", "./x.cue:1:11"),
            (
                "a: {x: {x.q}, out: (x): 1, for _ in out {}}",
                "./x.cue:1:21",
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(errors[0].path, "a.out");
            assert_eq!(errors[0].msg, "key value of dynamic field not yet known");
            assert_eq!(errors[0].positions, [position]);
        }
        let errors = export_diagnostics("a: {x: {x.q}, out: (x): 1}");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].msg, "undefined field: q");
        assert_eq!(
            errors[1].msg,
            "invalid dynamic field key: undefined field: q"
        );
        let errors = export_diagnostics("a: {x: x.q, out: (x): 1, for _ in out {}}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(
            errors[0].msg,
            "key value of dynamic field must be concrete, found _"
        );
    }

    #[test]
    fn for_source_runs_tasks_that_can_add_fields() {
        for (body, path, msg, pos) in [
            (
                "{}",
                "b",
                "cannot range over x.a (incomplete type _)",
                "./x.cue:1:43",
            ),
            (
                "{if true {}}",
                "b",
                "cannot range over x.a (incomplete type _)",
                "./x.cue:1:53",
            ),
            (
                "{k: 1}",
                "b.x.a",
                "cannot range over 1 (found int, want list or struct)",
                "./x.cue:1:26",
            ),
            (
                "{(\"k\"): 1}",
                "b.x.a",
                "cannot range over 1 (found int, want list or struct)",
                "./x.cue:1:26",
            ),
        ] {
            let src = "b: {let x = {a:{for _ in 1 BODY}}, for _ in x.a {}}".replace("BODY", body);
            let errors = export_diagnostics(&src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(errors[0].path, path, "{src}");
            assert_eq!(errors[0].msg, msg, "{src}");
            assert_eq!(errors[0].positions, [pos], "{src}");
        }
        for (src, expected) in [
            (
                "b: {for _ in ({a:{x:1, for _ in 1 {}}}).a {y:2}}",
                r#"{"b":{"y":2}}"#,
            ),
            ("b: {for _ in {for _ in {} {}} {}}", r#"{"b":{}}"#),
        ] {
            let mut ctx = super::Context::new();
            let v = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(v).unwrap(), expected, "{src}");
        }
    }

    #[test]
    fn for_source_resumes_on_full_read() {
        for (inner, msg, positions) in [
            (
                "for _ in 1 {}",
                "cannot range over 1 (found int, want list or struct)",
                &["./x.cue:2:14"][..],
            ),
            ("if false {}", "incomplete value _", &["./x.cue:2:4"]),
            (
                "if true {}",
                "incomplete value struct",
                &["./x.cue:2:4", "./x.cue:2:13"],
            ),
        ] {
            let errors = export_diagnostics(&format!("b: {{for _ in a {{}}}}\na: {{{inner}}}"));
            assert_eq!(errors.len(), 2, "{inner}: {errors:?}");
            let a = errors.iter().find(|e| e.path == "a").unwrap();
            assert_eq!(a.msg, msg);
            assert_eq!(a.positions, positions);
            let b = errors.iter().find(|e| e.path == "b").unwrap();
            assert_eq!(b.msg, "cannot range over a (incomplete type _)");
            assert_eq!(b.positions, ["./x.cue:1:14"]);
        }
    }

    #[test]
    fn for_source_looks_up_shared_self_before_expansion() {
        let mut ctx = super::Context::new();
        let v = ctx.compile_str("x.cue", "@experiment(aliasv2)\nlet G = self\na:1\n#y: {b:[G], c:[for e in b for k,v in e {v}]}.c").unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"a":1}"#);
    }

    #[test]
    fn custom_error_reads_the_parent_before_it_fails() {
        let errors = export_diagnostics(
            r#"@experiment(aliasv2)
x: {b:1, *{b:2} | error("bad \(self)")}"#,
        );
        assert_eq!(errors[0].msg, "bad {b:1}");
        let errors = export_diagnostics(
            r#"@experiment(aliasv2)
x: {a:1, b:{v:1,w:1}, name:string, *{} | error("bad \(self)")}
x:b:#D
#D:{}"#,
        );
        assert_eq!(
            errors[3].msg,
            "bad {a:1,b:_|_(x.b.v: field not allowed (and 1 more errors)),name:_|_(cycle error)}"
        );
    }

    #[test]
    fn custom_error_interpolates_each_part_independently() {
        let errors = export_diagnostics(r#"x: error("value \({x:1}) \(1 & 2) \(1+2)")"#);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].msg, "value {x:1} (1 & 2) 3");
        assert_eq!(
            errors[0].positions,
            ["./x.cue:1:4", "./x.cue:1:19", "./x.cue:1:28"]
        );

        let errors = export_diagnostics(r#"x: {v: "a" | error("bad: \(w)"), v: "z", w: x: v}"#);
        assert_eq!(errors[0].msg, "bad: {x:_|_}");
    }

    #[test]
    fn evaluated_disjunctions_exchange_defaults_with_the_first_alternatives() {
        let errors = export_diagnostics(
            r#"a: v: bool | {x:1} | *true
b: error("bad \(a)")"#,
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].msg, "bad {v:*true | {x:1} | bool}");
        let errors = export_diagnostics("a: {v:1|2|*3|*4} | {w:1}");
        assert_eq!(
            errors[0].msg,
            "incomplete value {v:*3 | *4 | 1 | 2} | {w:1}"
        );
    }

    #[test]
    fn custom_error_format_directives() {
        for (src, want) in [
            (r#"x: error("50%% %s")"#, "50%% %s"),
            (r#"x: error("100% \(1)")"#, "100%v%!(EXTRA string=1)"),
            (
                r#"x: error("%% %d \(42)")"#,
                "% %!d(string=42) %!v(MISSING)",
            ),
            (
                r#"x: error("%[2]T %[1]v \(int), \(1/0)")"#,
                "adt.Formatter int (1 / 0), %!v(MISSING)",
            ),
            (
                r#"x: error("%[1]q %[1]v \({a:1})")"#,
                r#""{a:1}" {a:1} %!v(MISSING)"#,
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}");
            assert_eq!(errors[0].msg, want, "{src}");
        }
    }

    #[test]
    fn custom_error_preserves_input_positions() {
        let errors = export_diagnostics("x: >10 | error(\"bad\")\nx: 3");
        assert_eq!(errors[0].msg, "bad");
        assert_eq!(
            errors[0].positions,
            ["./x.cue:1:10", "./x.cue:1:4", "./x.cue:2:4"]
        );
        let errors = export_diagnostics("x: error\ny: x(\"msg\")");
        assert_eq!(errors[0].msg, "incomplete value error()");
        assert_eq!(errors[0].positions, Vec::<String>::new());
        assert_eq!(errors[1].msg, "msg");
        assert_eq!(errors[1].positions, ["./x.cue:2:4"]);
    }

    #[test]
    fn custom_error_uses_string_conversion_for_plain_arguments() {
        assert_eq!(export_diagnostics("x: error(2.00)")[0].msg, "2.00");
        assert_eq!(export_diagnostics("x: error(int)")[0].msg, "");
        let errors = export_diagnostics("x: error({a:1})");
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].msg, "");
        assert_eq!(
            errors[1].msg,
            "cannot use {a:1} (type struct) as type (bool|string|bytes|number)"
        );
    }

    #[test]
    fn custom_error_in_list_survives_package_calls() {
        let errors = export_diagnostics("import \"list\"\nx: list.Take([error(\"boom\")], 0)");
        assert_eq!(errors[0].msg, "error in call to list.Take: boom");
        assert_eq!(errors[0].positions, ["./x.cue:2:4", "./x.cue:2:15"]);
        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str(
                "x.cue",
                r#"x: len([error("boom")]), y: or([1, error("bad")])"#,
            )
            .unwrap();
        assert_eq!(ctx.export_json(value).unwrap(), r#"{"x":1,"y":1}"#);
    }

    #[test]
    fn selector_reads_the_field_set_before_the_cycle_is_final() {
        let errors = export_diagnostics("X:{a:b.a,b:X & {}}");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].path, "X.b.b");
        assert_eq!(errors[0].msg, "structural cycle");
        assert_eq!(errors[1].path, "X.b.a");
        assert_eq!(errors[1].msg, "undefined field: a");
        assert_eq!(errors[1].positions, ["./x.cue:1:8", "./x.cue:1:10"]);

        let errors = export_diagnostics("X:{b:X & {},a:b.a}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "X.b.b");
        assert_eq!(errors[0].msg, "structural cycle");
    }

    #[test]
    fn inline_cycle_keeps_the_input_constraint() {
        let errors =
            export_diagnostics("f:{in:number,out:in+1}\na:(f & {in:b}).out\nb:(f & {in:a}).out");
        let input = errors.iter().find(|e| e.path == "in").unwrap();
        assert_eq!(input.msg, "non-concrete value number in operand to +");
        assert_eq!(
            input.positions,
            ["./x.cue:1:18", "./x.cue:1:7", "./x.cue:3:12"]
        );
    }

    #[test]
    fn mutual_inline_recursion_keeps_both_template_sources() {
        let errors = export_diagnostics(
            "f2:(f & {n:2}).out\nfRec:{nn:int,out:(f & {n:nn}).out}\nf:{n:int,out:(fRec & {nn:n-1}).out}",
        );
        let sources: Vec<_> = errors
            .iter()
            .filter(|e| e.msg == "structural cycle")
            .flat_map(|e| &e.positions)
            .map(String::as_str)
            .collect();
        assert_eq!(sources, ["./x.cue:2:19", "./x.cue:3:15"]);
    }

    #[test]
    fn inline_cycles_follow_unevaluated_let_bindings() {
        for (src, path, pos, total) in [
            (
                "f: {n: _, let N = n, out: {r: {f, n: N}.out}}\nout: {f, n: 1}.out",
                "f.out.r.r",
                "./x.cue:1:31",
                2,
            ),
            (
                "fns: g: {x: _, let X = x, out: {n: _, out: (fns.g & {x: X}).out}}\nout: (fns.g & {x: fns.g}).out",
                "fns.g.out.out.out",
                "./x.cue:1:44",
                4,
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), total, "{errors:?}");
            let cycle = errors.iter().find(|e| e.path == path).unwrap();
            assert_eq!(cycle.msg, "structural cycle");
            assert_eq!(cycle.positions, [pos]);
        }
    }

    #[test]
    fn export_validates_shared_arcs_in_insertion_order() {
        let errors = export_diagnostics("a: {#T, x: #T, x: x: #T, #T:{in:x,x:_}}");
        let paths: Vec<_> = errors.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, ["a.x.x.in", "a.x.x.x"]);
    }

    #[test]
    fn recursive_validators_keep_their_reference_paths() {
        let errors = export_diagnostics("_x: matchN(2, [_x, _x])\nx: 3 & _x");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].msg.ends_with("0 matched, expected 2"));
        assert!(errors[1].msg.ends_with("structural cycle"));
        assert_eq!(
            errors[1].positions,
            [
                "./x.cue:1:5",
                "./x.cue:1:12",
                "./x.cue:1:16",
                "./x.cue:1:20",
                "./x.cue:2:4"
            ]
        );
        let errors = export_diagnostics("_y: matchIf(_y,_y,_y)\ny: 3 & _y");
        assert_eq!(errors.len(), 1);
        assert!(errors[0].msg.ends_with("structural cycle"));
        assert_eq!(
            errors[0].positions,
            ["./x.cue:1:5", "./x.cue:1:19", "./x.cue:2:4"]
        );
    }

    #[test]
    fn recursive_validator_distinguishes_optional_and_required_fields() {
        let errors = export_diagnostics("#S: matchN(1, [{n: #S}])\ns: #S & {n:n:_}");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[1].path, "s.n");
        assert!(errors[1].msg.ends_with("structural cycle"));
        let errors = export_diagnostics("#S: matchN(1, [{n?: #S}])\ns: #S & {n:n:_}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "s.n.n");
        assert_eq!(errors[0].msg, "incomplete value _");
    }

    #[test]
    fn match_n_cannot_override_a_nested_default() {
        let errors = export_diagnostics("v: {a: *3 | int} & matchN(1, [{a: 2}])");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].msg, "conflicting values 2 and 3");
        assert_eq!(errors[0].positions, ["./x.cue:1:9", "./x.cue:1:35"]);
        assert!(errors[1].msg.ends_with("0 matched, expected 1"));
    }

    #[test]
    fn interpolation_preserves_the_source_of_each_disjunction_error() {
        for (src, path, positions) in [
            (
                r#"y: "\((1|2) & 3)""#,
                "y",
                &["./x.cue:1:4", "./x.cue:1:7"][..],
            ),
            (
                r#"x: (1|2) & 3
y: "\(x)""#,
                "x",
                &["./x.cue:2:4"][..],
            ),
            (r#"y: ({x: (1|2) & 3, z: "\(x)"} & {}).z"#, "x", &[][..]),
        ] {
            let mut ctx = super::Context::new();
            let root = ctx.compile_str("x.cue", src).unwrap();
            let y = ctx.compile_expr(root, "y").unwrap();
            let errors = ctx.export_json(y).unwrap_err().diagnostics;
            assert_eq!(errors.len(), 3, "{errors:?}");
            assert_eq!(errors[0].positions, positions);
            for (d, msg) in errors.iter().zip([
                "2 errors in empty disjunction:",
                "conflicting values 1 and 3",
                "conflicting values 2 and 3",
            ]) {
                assert_eq!(d.path, path);
                let prefix = if positions.is_empty() {
                    ""
                } else {
                    "invalid interpolation: "
                };
                assert_eq!(d.msg, format!("{prefix}{msg}"));
            }
        }
    }

    #[test]
    fn a_disjunction_down_to_one_value_has_no_default() {
        // Go's crossProduct: the default of `(*1 | 2) & 1` does not carry into `| 3`.
        let e = export_err("g: (*1 | 2) & 1\nh: g | 3\n");
        assert!(e[0].0.starts_with("incomplete value 1 | 3"), "{e:?}");
    }

    #[test]
    fn a_disjunct_fails_with_every_field_closedness_rejects() {
        // Go's `checkTypos` joins all of a disjunct's disallowed fields into its error.
        let e = export_err("#A: {x: *{a: 1} | {c: 1}}\n#B: {x: {b: 1}}\nc: #A & #B\n");
        assert!(e[0].0.starts_with("3 errors in empty disjunction"), "{e:?}");
        // A disallowed field's own fields are not allowed either, so it fails the disjunct
        // and the fields after it go unchecked (`getReqSets`, `failsDisjunct`).
        let e =
            export_err("o: x: {y: {t: 1}}\nn: x: *{r: 1} | {y: q: 1}\n#O: o\n#N: n\n#B: #O & #N\n");
        assert!(e[0].0.starts_with("3 errors in empty disjunction"), "{e:?}");
    }

    #[test]
    fn kind_conflicts_name_what_set_the_kind() {
        // Go's `kindExpr`: the value that last changed the kind, a predeclared range as one.
        let e = export_err("a: int & 1 & \"a\"\nb: int8 & \"a\"\n");
        let msgs: Vec<&str> = e.iter().map(|(m, _)| m.as_str()).collect();
        assert!(
            msgs.iter()
                .any(|m| m.starts_with("conflicting values int and \"a\"")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.starts_with("conflicting values int8 and \"a\"")),
            "{msgs:?}"
        );
        let (_, pos) = e.iter().find(|(m, _)| m.contains("int and")).unwrap();
        assert_eq!(pos.len(), 2, "{pos:?}");
    }

    #[test]
    fn unify_accept_checks_outer_fields_and_nested_definitions() {
        let mut ctx = crate::Context::new();
        let root = ctx
            .compile_str(
                "test.cue",
                "#T: {a: int}\n#T: {b: int}\n#T: {c: int}\n#OnlyA: {a: int}\n",
            )
            .unwrap();
        let schema = ctx.lookup(root, "#T").unwrap();
        let only_a = ctx.lookup(root, "#OnlyA").unwrap();
        let (_, parts) = ctx.expr(schema);
        let pair = ctx.unify_accept(parts[0], parts[1], schema);
        ctx.validate(pair, false).unwrap();
        let rejected = ctx.unify_accept(parts[0], parts[1], only_a);
        assert!(ctx.error_message(rejected).contains("field not allowed: b"));
        let nested = ctx.unify_accept(pair, parts[2], schema);
        assert!(ctx.validate(nested, false).is_err());
    }

    #[test]
    fn error_positions() {
        // The primary position first (here the interpolation), then the others sorted.
        let e = export_err("a: int\nb: \"x\\(a)\"\n");
        let (msg, pos) = &e[1];
        assert!(msg.contains("invalid interpolation"), "{msg}");
        assert_eq!(pos.len(), 2);
        assert!(
            pos[0].ends_with("2:4") && pos[1].ends_with("1:4"),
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
    fn list_sort_binds_inputs_before_comparator_comprehensions() {
        let src = r#"import "list"
a: list.Sort(list.Range(0, 4, 1), list.Descending)
b: list.Sort([3, 1, 2], {
    x: *0 | int
    y: *0 | int
    less: bool
    if x < y {less: true}
    if x >= y {less: false}
})
c: list.Sort([for v in [4, 2, 3] {v}], list.Ascending)
"#;
        let mut ctx = super::Context::new();
        let value = ctx.compile_str("x.cue", src).unwrap();
        assert_eq!(
            ctx.export_json(value).unwrap().trim(),
            r#"{"a":[3,2,1,0],"b":[1,2,3],"c":[2,3,4]}"#
        );
    }

    #[test]
    fn nested_validators_keep_field_paths_and_positions() {
        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str("x.cue", "x: {b:{}} & matchN(1, [{b:matchN(1, [{a!: _}])}])")
            .unwrap();
        let mut error = ctx.export_json(value).unwrap_err();
        error.sanitize(std::path::Path::new("."));
        assert_eq!(
            error.to_string(),
            "x: invalid value {b:{}} (does not satisfy matchN): 0 matched, expected 1:
    ./x.cue:1:13
    ./x.cue:1:4
    ./x.cue:1:20
x.b: invalid value {} (does not satisfy matchN): 0 matched, expected 1:
    ./x.cue:1:27
    ./x.cue:1:7
    ./x.cue:1:34
x.b.a: field is required but not present:
    ./x.cue:1:27
    ./x.cue:1:7
    ./x.cue:1:39"
        );
    }

    #[test]
    fn required_let_keeps_fields_for_later_selectors() {
        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str(
                "x.cue",
                "a: {b!: {c!: int, k: 3}}\nlet x = a.b\no: x.c\np: x\nq: x.k + 1\n",
            )
            .unwrap();
        let mut error = ctx.export_json(value).unwrap_err();
        error.sanitize(std::path::Path::new("."));
        assert_eq!(
            error.to_string(),
            "a.b: field is required but not present:
    ./x.cue:1:5
p: required field missing: b:
    ./x.cue:2:11
o: required field missing: c:
    ./x.cue:3:6"
        );
    }

    #[test]
    fn ordered_bounds_use_the_tightest_constraint_and_its_source() {
        for (src, message, first) in [
            (
                "x:<10 & 12 & <5",
                "invalid value 12 (out of bound <5)",
                "./x.cue:1:14",
            ),
            (
                "x: <5 & 12 & <10",
                "invalid value 12 (out of bound <5)",
                "./x.cue:1:4",
            ),
            (
                "x: >10 & 5 & <2",
                "incompatible integer bounds <2 and >10",
                "./x.cue:1:14",
            ),
            (
                "x: <10 & (5+6) & <10",
                "invalid value 11 (out of bound <10)",
                "./x.cue:1:18",
            ),
            (
                "x: <=10 & (5+6) & <=10",
                "invalid value 11 (out of bound <=10)",
                "./x.cue:1:4",
            ),
            (
                r#"x: >"b" & "a" & >"d""#,
                r#"invalid value "a" (out of bound >"d")"#,
                "./x.cue:1:17",
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src} {errors:?}");
            assert_eq!(errors[0].msg, message);
            assert_eq!(errors[0].positions[0], first);
        }
    }

    #[test]
    fn recursive_calls_keep_noncyclic_alternatives() {
        for (body, expected) in [
            ("g(n-1)|n", "-1 | 0 | 1"),
            ("g(n+1)|g(n+10)|n", "3 | 13 | 22 | 12 | 2 | 21 | 11 | 1"),
        ] {
            let src = format!("@experiment(functions)\ng:func(n:int)->int:{body}\nout:g(1)");
            let errors = export_diagnostics(&src);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].msg, format!("incomplete value {expected}"));
        }
    }

    #[test]
    fn nested_function_results_keep_the_first_failed_field() {
        let src =
            "@experiment(functions)\nf:func(n:int):{v:n&2,b:n&3}\ng:func(n:int):{a:f(n)}\nout:g(1)";
        let errors = export_diagnostics(src);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "out.a.v");
        assert_eq!(errors[0].msg, "conflicting values 1 and 2");
    }

    #[test]
    fn function_errors_retain_their_sources() {
        for (src, positions) in [
            (
                "add:func(a:int,b:int)->int:a+b\nb:add(1,...)&add(2,...)",
                &["./x.cue:2:5"][..],
            ),
            (
                "f:func(n:int)->int:n\nout:f(_)",
                &["./x.cue:2:16", "./x.cue:3:5"],
            ),
            (
                "fix:func(f:_):{let g=func(x:_):f(func(n:_):x(x)(n)),g(g)}\nout:fix(func(self:_):func(n:int):self(n+1))(0)",
                &["./x.cue:2:44"],
            ),
        ] {
            let errors = export_diagnostics(&format!("@experiment(functions)\n{src}"));
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].positions, positions);
        }
    }

    #[test]
    fn returned_closures_keep_the_selector_that_supplied_them() {
        let src = "@experiment(functions)\n_m: func(n:int) -> _: {f: func() -> int: n}.f\nb: _m(1) & _m(2)";
        let errors = export_diagnostics(src);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "b");
        assert_eq!(errors[0].positions, ["./x.cue:2:27", "./x.cue:2:23"]);
        let mut ctx = super::Context::new();
        let same = src.replace("_m(1) & _m(2)", "(_m(1) & _m(1))()");
        let v = ctx.compile_str("x.cue", &same).unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"b":1}"#);
    }

    #[test]
    fn try_clauses_follow_go_function_signature_rules() {
        let prefix = "@experiment(functions)\n@experiment(try)\n";
        let errors = export_diagnostics(&format!(
            "{prefix}_m:func(n:int) -> _: func() -> _: {{try {{a:n}}}}\nx: (_m(1) & _m(1))()"
        ));
        assert_eq!(
            errors[0].msg,
            "conflicting function implementations: the same function literal is closed over different values"
        );
        let src = "#T:{a:int,try y=a? {b:0 & y}}\n_f: func(x:{a:0,...}) -> int: 0\nx: ((func(x:#T) -> int) & _f)({a:0})";
        let errors = export_diagnostics(&format!("{prefix}{src}"));
        assert_eq!(
            errors[0].msg,
            "parameter x of function accepts {a:0,...}, but its signature requires #T"
        );
        let mut ctx = super::Context::new();
        let plain = src.replace("try y=a? {b:0 & y}", "try {b:0 & a?}");
        let v = ctx
            .compile_str("x.cue", &format!("{prefix}{plain}"))
            .unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"x":0}"#);
    }

    #[test]
    fn reciprocal_bounds_use_the_known_scalar_before_the_other_bound() {
        for (src, path, bound) in [
            ("min: <max, max: >min, min: 5, max: 5", "min", "<5"),
            ("max: >min, min: <max, min: 5, max: 5", "max", ">5"),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].path, path);
            assert_eq!(
                errors[0].msg,
                format!("invalid value 5 (out of bound {bound})")
            );
        }
        let errors = export_diagnostics("a: <b, a: 5, b: 5, b: >10");
        assert_eq!(
            errors.iter().map(|d| d.path.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[test]
    fn bottom_comparison_checks_scalar_defaults_and_fatal_child_errors() {
        let mut ctx = super::Context::new();
        let src = "let a = string
        let b = {inner: 1 & 2}
        let c = {}
        let d = {x: c.unknown}
        let e = 1 | 2
        let f = *string | 2
        checks: [a == _|_, b == _|_, d != _|_, e != _|_, f == _|_]";
        let v = ctx.compile_str("x.cue", src).unwrap();
        assert_eq!(
            ctx.export_json(v).unwrap(),
            r#"{"checks":[true,true,true,true,true]}"#
        );
    }

    #[test]
    fn bottom_comparison_records_the_guard_that_forced_closedness() {
        for condition in ["x != _|_", "_|_ != x"] {
            let errors = export_diagnostics(&format!(
                "result: [for x in all if {condition} {{x}}]\nall: [#A & {{x: 1}}]\n#A: {{}}"
            ));
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].path, "all.0.x");
            assert_eq!(errors[0].positions, ["./x.cue:1:26", "./x.cue:2:13"]);
        }
    }

    #[test]
    fn missing_fields_observe_the_state_of_the_let_binding() {
        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str(
                "forward.cue",
                "#X: {a:c.missing, let c = #Foo}\n#Foo:{bar:1}\ny:1",
            )
            .unwrap();
        assert_eq!(ctx.export_json(value).unwrap(), r#"{"y":1}"#);
        for src in [
            "#X: {let c = #Foo, a:c.missing}\n#Foo:{bar:1}\ny:1",
            "#X: {a:c.missing, let c = close({x:1&2})}\ny:1",
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors[0].path, "#X.a");
            assert_eq!(errors[0].msg, "undefined field: missing");
        }
    }

    #[test]
    fn a_failed_temporary_operand_keeps_its_own_missing_field_error() {
        let errors = export_diagnostics(
            "#D: {p: {}, out: {a: p.bad}}\n#X: {let c = (#D & {}).out, a: c.role}\ny: 1",
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "#D.out.a");
        assert_eq!(errors[0].msg, "undefined field: bad");
    }

    #[test]
    fn a_let_field_can_check_the_value_that_reads_it() {
        for choice in ["string|int", "int|string"] {
            let src = format!("let L={{x:1 & !=r,out:x+0}}\nr:L.out & ({choice})");
            let errors = export_diagnostics(&src);
            assert_eq!(errors.len(), 3);
            assert_eq!(errors[1].path, "L.x");
            assert_eq!(errors[1].msg, "invalid value 1 (out of bound !=1)");
            assert_eq!(errors[2].positions, ["./x.cue:1:16"]);
            let mut ctx = super::Context::new();
            let value = ctx
                .compile_str("x.cue", &src.replace("x+0", "x+1"))
                .unwrap();
            assert_eq!(ctx.export_json(value).unwrap(), r#"{"r":2}"#);
        }
    }

    #[test]
    fn comprehension_let_checks_run_at_the_destination() {
        let src = "r:[for v in [1,2] let y=v&!=2 if y>0 {y}]";
        let errors = export_diagnostics(src);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "r.1");
        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str("x.cue", &src.replace("{y}", "{y+0}"))
            .unwrap();
        assert_eq!(ctx.export_json(value).unwrap(), r#"{"r":[1,2]}"#);
    }

    #[test]
    fn shared_definition_reports_each_failed_field_once() {
        let mut ctx = super::Context::new();
        let value = ctx.compile_str("x.cue", "#D: {a:1&2}\nr:#D").unwrap();
        let error = ctx.export_json(value).unwrap_err();
        assert_eq!(error.diagnostics.len(), 1);
        assert_eq!(error.diagnostics[0].path, "#D.a");
    }

    #[test]
    fn a_failed_branch_does_not_finish_a_shared_scalar() {
        let errors = export_diagnostics("a: b + 2 & 8 | b + 3 & 9\na: 9\nb: 6 & a-2");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "b");
        assert_eq!(errors[0].msg, "conflicting values 7 and 6");

        let errors = export_diagnostics("a: b+1 | c+5\nb: c + 2\nc: a - 3\nc: 8");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].msg, "incomplete value 11 | 13");
        assert_eq!(errors[1].path, "c");
        assert_eq!(errors[1].msg, "unresolved disjunction 11 | 13 (type int)");
    }

    #[test]
    fn missing_fields_eliminate_only_the_alternative_that_needs_them() {
        for src in [
            "x:*x[0]|0",
            "x:[*x[0]|0][0]",
            "x:{a:*x[0]|0}.a",
            "x: (*x.a|0)+0",
            "x: x[0]+1 | 0",
        ] {
            let mut ctx = super::Context::new();
            let v = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(v).unwrap(), r#"{"x":0}"#, "{src}");
        }
        let errors = export_diagnostics("x:[x[0]][0]");
        assert_eq!(errors[0].msg, "incomplete value _");
        assert_eq!(errors[0].positions, ["./x.cue:1:3"]);
        let errors = export_diagnostics("x: x[0]+1 | x[1]");
        assert_eq!(errors.len(), 3);
        assert_eq!(errors[0].msg, "2 errors in empty disjunction:");
        assert_eq!(errors[1].msg, "index out of range [0] with length 1");
        assert_eq!(errors[2].msg, "index out of range [1] with length 0");
    }

    #[test]
    fn embedded_self_lookup_waits_for_the_struct_marker() {
        // Issue 4422. A list comprehension has an implicit embedding around
        // its result. Missing fields are incomplete until that value is used.
        let mut ctx = super::Context::new();
        let src = r#"@experiment(aliasv2)
#D: {
    xs: [for i in [1] {"\(self.settings.prefix)\(i)"}]
    for k in xs {hosts: (k): 1}
}"#;
        let v = ctx.compile_str("x.cue", src).unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), "{}");
        for body in [
            "#D: close({self.missing})",
            "#D: {x: self.missing}",
            "x: {self.missing}",
        ] {
            let errors = export_diagnostics(&format!("@experiment(aliasv2)\n{body}"));
            assert_eq!(errors[0].msg, "undefined field: missing", "{body}");
        }
    }

    #[test]
    fn inline_selection_drops_only_inherited_closedness() {
        let mut ctx = super::Context::new();
        let v = ctx
            .compile_str(
                "x.cue",
                "#X:{a:b:d:1,a:b:empty,empty:{}}\ny:(#X.a & {}).b & {z:2}",
            )
            .unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"y":{"d":1,"z":2}}"#);
        let errors = export_diagnostics("#X:{a:b:d:1,a:b:empty,empty:{}}\ny:#X.a.b & {z:2}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "y.z");
        assert_eq!(errors[0].msg, "field not allowed");
    }

    #[test]
    fn validators_report_the_closed_field_and_the_call() {
        for validator in ["matchN(1,[{...}])", "matchIf({}, {...}, {...})"] {
            let src = format!("#A: {validator} & close({{a?:int}})\nx:#A & {{b:1}}");
            let errors = export_diagnostics(&src);
            assert_eq!(errors.len(), 1, "{src} {errors:?}");
            assert_eq!(errors[0].path, "x.b");
            assert_eq!(errors[0].positions, ["./x.cue:1:5", "./x.cue:2:9"]);
        }
    }

    #[test]
    fn repeated_definitions_keep_nested_permissions() {
        for src in [
            "#B: x: n: 1\n#E: #B & {x: {}}\na: #B & #E",
            "#B: x: n: 1\n#E: #B & {x: {}}\na: #E & #B",
            "#B: [string]: n: 1\n#E: #B & {x: {}}\na: {#B,#E}",
        ] {
            let mut ctx = super::Context::new();
            let v = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(v).unwrap(), r#"{"a":{"x":{"n":1}}}"#);
        }
        for (src, path) in [
            (
                "#B: x: n: 1\n#E: #B & {x: {}}\na: #B & #E & {x:z:2}",
                "a.x.z",
            ),
            ("#B: x: n: 1\n#E: {x: {}}\na: #B & #E", "a.x.n"),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].path, path);
            assert_eq!(errors[0].msg, "field not allowed");
        }
    }

    #[test]
    fn disjuncts_preserve_shared_definitions_and_let_fields() {
        for (src, message) in [
            (
                "#T: {a:1,b?:string}\n#N: #T|{a:int}\nx:#T & #N",
                "incomplete value ~(#T) | {a:1,b?:_|_(x.b: field not allowed)}",
            ),
            (
                "a: _ | {let Y = 1, _ | {x:Y}}",
                "incomplete value _ | _ | {let Y#1=1,x:1}",
            ),
            (
                "a: {let X=1,x:X}|{let X=1,x:X}",
                "incomplete value {let X#1=1,x:1} | {let X#2=1,x:1}",
            ),
            ("a: _ | {_ | {x:1}}", "incomplete value _ | {x:1}"),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].msg, message);
        }
    }

    #[test]
    fn embedded_fields_receive_only_changes_from_their_own_branch() {
        for src in ["x:{y:1|{y:1},y}", "x:{y:{y:1}|1,y}"] {
            let mut ctx = super::Context::new();
            let v = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(v).unwrap(), r#"{"x":{"y":1}}"#);
        }
        let errors = export_diagnostics("x:{y:1|{y:2},y}");
        assert_eq!(errors[0].msg, "4 errors in empty disjunction:");
        assert_eq!(errors[2].path, "x.y");
        let errors = export_diagnostics("x:{y:1|{y:1},y, if true {y:1}}");
        assert_eq!(errors[0].path, "x");
        assert_eq!(
            errors[0].positions,
            ["./x.cue:1:3", "./x.cue:1:14", "./x.cue:1:28"]
        );
        let errors = export_diagnostics("x:{y:{y:1},y:2,y}");
        assert_eq!(errors[0].path, "x.y");
        assert_eq!(
            errors[0].positions,
            ["./x.cue:1:3", "./x.cue:1:9", "./x.cue:1:16"]
        );
    }

    #[test]
    fn unresolved_selections_point_to_the_operand() {
        for src in [
            "x:c.e\nc:{d:1,e:2}|{d:2,e:3}",
            "x:c[\"e\"]\nc:{d:1,e:2}|{d:2,e:3}",
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 2);
            assert_eq!(errors[0].path, "c");
            assert_eq!(errors[1].path, "x");
            assert_eq!(errors[1].positions, ["./x.cue:1:3"]);
        }
    }

    #[test]
    fn cycle_failures_keep_the_first_disjunction_reader() {
        let errors = export_diagnostics("a: b & 8 | d & 9\nb: c + 2\nc: 6 & a-2 | d & 9\nd: b + 2");
        assert_eq!(errors.len(), 5, "{errors:?}");
        assert_eq!(errors[0].msg, "4 errors in empty disjunction:");
        assert_eq!(errors[1].path, "b");
        assert_eq!(errors[1].msg, "unresolved disjunction: c");
        assert_eq!(errors[2].path, "c");
        assert_eq!(errors[2].msg, "3 errors in empty disjunction:");
        assert_eq!(errors[2].positions, ["./x.cue:2:4"]);
        assert_eq!(errors[3].msg, "unresolved disjunction: a");
        assert_eq!(errors[4].msg, "cycle with field: b");
    }

    #[test]
    fn scalar_disjunction_cycles_different_alternatives() {
        let ambiguous = "ambiguous default elimination by referencing b";
        let cycle = "cycle across unresolved disjunction referenced by b";
        for (src, message, positions) in [
            (
                "a: 1|2\na: <b\nb: 1|2\nb: >a",
                ambiguous,
                &["4:5", "2:4", "3:4", "4:4"][..],
            ),
            (
                "a: 1|2\na: <b\nb: 1|2\nb: >a\na: >0",
                ambiguous,
                &["4:5", "3:4", "4:4", "5:4"],
            ),
            (
                "a: 0|1\na: !=b\nb: 0|1\nb: !=a\na: 0|1",
                ambiguous,
                &["4:6", "3:4", "4:4"],
            ),
            ("a: 0|1|2\na: !=b\nb: 0|1\nb: !=a", cycle, &["3:4", "4:4"]),
            (
                "#B: 0|1\na: 0|1\na: 0|1\na: !=#B",
                "unresolved disjunction 0 | 1 (type int)",
                &["4:4"],
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}");
            assert_eq!(errors[0].msg, message, "{src}");
            assert_eq!(
                errors[0].positions,
                positions
                    .iter()
                    .map(|p| format!("./x.cue:{p}"))
                    .collect::<Vec<_>>(),
                "{src}"
            );
        }
        let errors = export_diagnostics("a: 1|2\na: >b\nb: 1|2\nb: <a");
        assert_eq!(
            errors.iter().map(|d| d.msg.as_str()).collect::<Vec<_>>(),
            [
                "2 errors in empty disjunction:",
                "invalid value 1 (out of bound <1)",
                "invalid value 2 (out of bound <1)",
                "3 errors in empty disjunction:",
            ]
        );
        for (src, alternatives) in [
            ("a: 0|1\na: !=b\nb: 0|1|2\nb: !=a", "1 | 2"),
            ("a: 0|1\na: !=b\nb: 0|1\nb: 0|1\nb: !=a", "0 | 1"),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 2);
            assert_eq!(
                errors[0].msg,
                format!("unresolved disjunction {alternatives} (type int)")
            );
            assert_eq!(errors[1].msg, format!("incomplete value {alternatives}"));
        }
        let errors = export_diagnostics("a: 0|1\na: !=b\nb: 1 |     0\nb: !=a\na:0|1\nb:0|1");
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].msg, cycle);
        assert_eq!(
            errors[0].positions,
            ["./x.cue:3:4", "./x.cue:3:12", "./x.cue:4:4", "./x.cue:6:3"]
        );
        assert_eq!(errors[1].msg, "incomplete value 1 | 0");
    }

    #[test]
    fn incomplete_operands_keep_both_errors() {
        for expr in ["a + b", "b + a"] {
            let errors = export_diagnostics(&format!("a: int\nb: string\nc: {expr}"));
            assert_eq!(errors.len(), 4, "{errors:?}");
            for (kind, pos) in [("int", "./x.cue:1:4"), ("string", "./x.cue:2:4")] {
                let msg = format!("non-concrete value {kind} in operand to +");
                let err = errors
                    .iter()
                    .find(|e| e.path == "c" && e.msg == msg)
                    .unwrap();
                assert_eq!(err.positions, ["./x.cue:3:4", pos]);
            }
        }
    }

    #[test]
    fn scalar_cycles_read_declared_constraints() {
        for (src, msg, positions) in [
            (
                "a: int\na: a+1",
                "non-concrete value int in operand to +",
                &["./x.cue:2:4", "./x.cue:1:4"][..],
            ),
            (
                "a: _\na: a+1",
                "non-concrete value _ in operand to +",
                &["./x.cue:2:4", "./x.cue:1:4"],
            ),
            (
                "a: a+1 & <=5",
                "non-concrete value <=5 in operand to +",
                &["./x.cue:1:4", "./x.cue:1:10"],
            ),
            ("a: a+1", "cycle with field: a", &["./x.cue:1:4"]),
            (
                "a: a+1\na: <=5",
                "non-concrete value <=5 in operand to +",
                &["./x.cue:1:4", "./x.cue:2:4"],
            ),
            (
                "a: int\nb: int\na: b+1\nb: a-1\na: <=5",
                "non-concrete value <=5 & int in operand to -",
                &["./x.cue:4:4", "./x.cue:1:4", "./x.cue:3:4", "./x.cue:5:4"],
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(errors[0].msg, msg, "{src}");
            assert_eq!(errors[0].positions, positions, "{src}");
        }
        let mut ctx = super::Context::new();
        let v = ctx
            .compile_str("x.cue", "a: int\nb: int\na: b+1\nb: a-1\na: c+1\nc: 10")
            .unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"a":11,"b":10,"c":10}"#);
    }

    #[test]
    fn scalar_disjunction_cycles() {
        let errors = export_diagnostics("a: 0|1\na: !=b\nb: 0|1\nb: !=a");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "a");
        assert_eq!(
            errors[0].msg,
            "ambiguous default elimination by referencing b"
        );
        assert_eq!(
            errors[0].positions,
            ["./x.cue:4:6", "./x.cue:3:4", "./x.cue:4:4"]
        );

        let errors = export_diagnostics("#V: 0 | 1\na: #V\na: !=b\nb: #V\nb: !=a\n#V: 0 | 1");
        assert_eq!(errors.len(), 2);
        assert_eq!(
            errors[0].msg,
            "cycle across unresolved disjunction referenced by b"
        );
        assert_eq!(
            errors[0].positions,
            ["./x.cue:1:9", "./x.cue:4:4", "./x.cue:5:4"]
        );
        assert_eq!(errors[1].msg, "incomplete value 0 | 1");

        for (src, expected) in [
            ("a: *1|0\na: !=b\nb: *1|0\nb: !=a", r#"{"a":1,"b":0}"#),
            ("a: *0|1\na: !=b\nb: *0|1\nb: !=a", r#"{"a":0,"b":1}"#),
            ("a: 0|1\na: !=b\nb: 0|1\nb: !=a\nb:0", r#"{"a":1,"b":0}"#),
        ] {
            let mut ctx = super::Context::new();
            let value = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(value).unwrap(), expected);
        }
    }

    #[test]
    fn loops_freeze_only_the_field_sets_they_read() {
        for (src, expected) in [
            ("a: {x:int, for k,v in a {(k):1}}", r#"{"a":{"x":1}}"#),
            (
                "a: {x:{y:1}, for k,v in a {(k):{z:1}}}",
                r#"{"a":{"x":{"y":1,"z":1}}}"#,
            ),
            ("a: x: 1\nfor k,v in a {a:z:2}", r#"{"a":{"x":1,"z":2}}"#),
            (
                "a: x: 1\nfor k,v in a {a:(\"x-y\"):v}\nif true {a: \"x-y\":1}",
                r#"{"a":{"x":1,"x-y":1}}"#,
            ),
            ("n:len({foo!:int, bar?:string, baz:1})", r#"{"n":1}"#),
        ] {
            let mut ctx = super::Context::new();
            let value = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(value).unwrap(), expected, "{src}");
        }
        let errors = export_diagnostics("a: {x:{y:1}, for k,v in a if len(v)>0 {(k):{z:1}}}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "a.x");
        assert_eq!(
            errors[0].msg,
            "adding field z not allowed as field set was already referenced"
        );
        assert_eq!(errors[0].positions, ["./x.cue:1:44", "./x.cue:1:14"]);
    }

    #[test]
    fn loop_reads_survive_new_conjuncts_on_an_ancestor() {
        let errors = export_diagnostics("a: x: {y:1}\nfor k,v in a if len(v)>0 {a:(k):{z:1}}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "a.x");
        assert_eq!(
            errors[0].msg,
            "adding field z not allowed as field set was already referenced"
        );
        assert_eq!(errors[0].positions, ["./x.cue:2:33"]);
        let errors = export_diagnostics("a:x:y:1\nfor k,v in a.x {a:x:(\"z\"):1}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "a.x");
        assert_eq!(
            errors[0].msg,
            "adding field z not allowed as field set was already iterated over by comprehension"
        );
        assert_eq!(errors[0].positions, ["./x.cue:2:27", "./x.cue:2:1"]);
    }

    #[test]
    fn length_considers_only_direct_pending_fields() {
        for (src, path, positions) in [
            (
                "a:x:y:1\nif len(a.x)>0 {a:x:z:1}",
                "a.x",
                ["./x.cue:2:8", "./x.cue:1:3"],
            ),
            (
                "a:{x:1, if len(a)>0 {z:1}}",
                "a",
                ["./x.cue:1:16", "./x.cue:1:1"],
            ),
            (
                "a:x:1\nfor k,v in a if len(a)>0 {a:z:1}",
                "a",
                ["./x.cue:2:1", "./x.cue:1:1"],
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}");
            assert_eq!(errors[0].path, path, "{src}");
            assert_eq!(errors[0].msg, "cyclic reference to field z", "{src}");
            assert_eq!(errors[0].positions, positions, "{src}");
        }
        for (src, expected) in [
            (
                "a:x:y:1\nif len(a)>0 {a:x:z:1}",
                r#"{"a":{"x":{"y":1,"z":1}}}"#,
            ),
            ("a:{x:1, if len(a)>0 {(\"z\"):1}}", r#"{"a":{"x":1,"z":1}}"#),
            (
                "a: x: {y:1}\nfor k,v in a if len(v)>0 {a:(k):{y:1}}",
                r#"{"a":{"x":{"y":1}}}"#,
            ),
        ] {
            let mut ctx = super::Context::new();
            let value = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(value).unwrap(), expected, "{src}");
        }
    }

    #[test]
    fn loops_report_new_dynamic_labels_at_the_first_iteration() {
        let errors = export_diagnostics("a: x: 1\nfor k,v in a {a:(\"x-y\"):v}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "a");
        assert_eq!(
            errors[0].msg,
            "adding field \"x-y\" not allowed as field set was already iterated over by comprehension"
        );
        assert_eq!(errors[0].positions, ["./x.cue:2:25", "./x.cue:2:1"]);

        let errors = export_diagnostics(
            "a: {x: 1, for k,v in b {(k+\"q\"):v}}\nb: {y: 1, for k,v in a {(k): v}}",
        );
        assert_eq!(errors.len(), 2);
        for (error, name) in errors.iter().zip(["xq", "yq"]) {
            assert_eq!(error.path, "a");
            assert_eq!(
                error.msg,
                format!(
                    "adding field {name} not allowed as field set was already iterated over by comprehension"
                )
            );
            assert_eq!(error.positions, ["./x.cue:1:33", "./x.cue:2:11"]);
        }
    }

    #[test]
    fn conditional_fields_wait_only_on_possible_producers() {
        for (left, right, expected) in [
            ("new", "new", r#"{"a":{"new":1},"b":{"new":2}}"#),
            ("bar", "new", r#"{"a":{"bar":1},"b":{}}"#),
            ("new", "foo", r#"{"a":{},"b":{"foo":2}}"#),
        ] {
            let src = format!(
                "a: {{if b.foo == _|_ {{{left}: 1}}}}\nb: {{if a.bar == _|_ {{{right}: 2}}}}"
            );
            let mut ctx = super::Context::new();
            let value = ctx.compile_str("x.cue", &src).unwrap();
            assert_eq!(ctx.export_json(value).unwrap(), expected, "{src}");
        }
    }

    #[test]
    fn bottom_checks_force_pending_children_in_dependency_order() {
        for base in ["{}", "_"] {
            for (start, first, second, path) in [
                ("a", "a == _|_ {b: z: 1}", "b != _|_ {a: z: 1}", "b"),
                ("b", "b != _|_ {a: z: 1}", "a == _|_ {b: z: 1}", "a"),
            ] {
                let src = format!("{start}: {base}\nif {first}\n{path}: {base}\nif {second}");
                let errors = export_diagnostics(&src);
                let error = errors.iter().find(|e| e.path == path).unwrap();
                assert_eq!(error.msg, "cyclic reference to field z", "{src}");
                assert_eq!(error.positions, ["./x.cue:4:4", "./x.cue:3:1"]);
                if base == "_" && path == "a" {
                    assert_eq!(errors.len(), 2);
                    assert_eq!(errors[0].msg, "incomplete value _");
                } else {
                    assert_eq!(errors.len(), 1);
                }
            }
        }
        let errors = export_diagnostics(
            "a: {}\nif a == _|_ {b: z: 1}\nb: {}\nif b != _|_ {c: z: 1}\nc: {}\nif c == _|_ {a: y: 1}",
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "b");
        assert_eq!(errors[0].msg, "cyclic reference to field z");
        for operand in ["a", "a.b"] {
            let errors =
                export_diagnostics(&format!("a: b: {{}}\nif {operand} != _|_ {{a: b: z: 1}}"));
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].path, "a.b");
            assert_eq!(errors[0].msg, "cyclic reference to field z");
            assert_eq!(errors[0].positions, ["./x.cue:2:4", "./x.cue:1:4"]);
        }
        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str(
                "x.cue",
                "a: {}\nif a == _|_ {b: z: 1}\nb: {}\nif b != _|_ {c: z: 1}",
            )
            .unwrap();
        assert_eq!(
            ctx.export_json(value).unwrap(),
            r#"{"a":{},"b":{},"c":{"z":1}}"#
        );
        let errors = export_diagnostics("a: {}\nif a != _|_ {a: z: 1}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].msg, "cyclic reference to field z");
    }

    #[test]
    fn pending_fields_of_an_expanded_struct_can_still_form_a_cycle() {
        for op in ["==", "!="] {
            let errors = export_diagnostics(&format!(
                "a: {{if e.x {op} _|_ {{e: y: true}}, if e.y == _|_ {{e: x: true}}, e: {{}}}}"
            ));
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].path, "a");
            assert_eq!(errors[0].msg, "cyclic reference to field x");
            assert_eq!(errors[0].positions, ["./x.cue:1:10"]);
        }
    }

    #[test]
    fn conditional_cannot_make_its_own_optional_field_exist() {
        let errors = export_diagnostics("a: {if a.b == _|_ {b: 1}, b?: int}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "a");
        assert_eq!(
            errors[0].msg,
            "circular dependency in evaluation of conditionals: a.b changed after evaluation"
        );
        assert_eq!(errors[0].positions, ["./x.cue:1:8"]);

        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str("x.cue", "a: {if a.b == _|_ {b: 1}, b: int}")
            .unwrap();
        assert_eq!(ctx.export_json(value).unwrap(), r#"{"a":{"b":1}}"#);
    }

    #[test]
    fn reclose_checks_each_alternative_and_only_its_own_spread_operands() {
        let mut ctx = super::Context::new();
        let header = "@experiment(explicitopen)\n#A:{a:1}\n#Z:{z:1}\n";
        for (src, expected) in [
            (
                "v: __reclose({(#A | {})...,b:2}) & {c:3}",
                r#"{"v":{"b":2,"c":3}}"#,
            ),
            (
                "v: __reclose({((#A | {}) & #Z)..., b:2}) & {z:1}",
                r#"{"v":{"b":2,"z":1}}"#,
            ),
        ] {
            let value = ctx.compile_str("x.cue", &format!("{header}{src}")).unwrap();
            assert_eq!(ctx.export_json(value).unwrap(), expected);
        }
        let errors = export_diagnostics(&format!(
            "{header}v: __reclose({{((#A | {{}}) & #Z)..., b:2}}) & {{c:3}}"
        ));
        assert_eq!(errors[0].msg, "3 errors in empty disjunction:");
        assert_eq!(
            errors.iter().map(|d| d.path.as_str()).collect::<Vec<_>>(),
            ["v", "v.a", "v.c", "v.z"]
        );
    }

    #[test]
    fn reclose_recovers_a_selected_definition_after_a_spread() {
        let errors = export_diagnostics(
            "@experiment(explicitopen)\n#D:{s:{a:1}}\nbefore:{#D...}\nv: __reclose({before.s...}) & {z:1}",
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "v.z");
        assert_eq!(errors[0].msg, "field not allowed");
        let errors = export_diagnostics(
            "@experiment(explicitopen)\n#D:{s:{a:1}}\nsel:x: (__reclose({(#D & {}).s...}) & {z:1}).z\nt: (sel & {}).x",
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "z");
        assert_eq!(errors[0].positions, ["./x.cue:3:9", "./x.cue:3:40"]);
    }

    #[test]
    fn close_preserves_the_constraints_of_a_reference() {
        let mut ctx = super::Context::new();
        let value = ctx
            .compile_str(
                "x.cue",
                "_x: {k:int, if k == 1 {y:1}}\na: close(_x) & {k:1}",
            )
            .unwrap();
        assert_eq!(ctx.export_json(value).unwrap(), r#"{"a":{"k":1,"y":1}}"#);
        let errors = export_diagnostics("_x: {k:int, if k == 1 {y:1}}\na: close(_x) & {k:1,z:2}");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "a.z");
        assert_eq!(errors[0].msg, "field not allowed");
    }

    #[test]
    fn close_preserves_the_source_of_its_argument() {
        let errors = export_diagnostics("n: 1\na: close(n) & {b:2}");
        assert_eq!(errors[0].positions, ["./x.cue:1:4", "./x.cue:2:15"]);
        let errors = export_diagnostics("b: close(close({k:int, if k == 1 {y:1}})) & {k:1}");
        assert_eq!(errors[0].path, "");
        assert_eq!(errors[0].msg, "non-concrete value int in operand to ==");
        assert_eq!(errors[0].positions, ["./x.cue:1:27", "./x.cue:1:19"]);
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
    fn integer_builtins_check_both_argument_values() {
        for name in ["div", "mod", "quo", "rem"] {
            let errors = export_diagnostics(&format!("x: {name}(x, 2)"));
            assert_eq!(errors.len(), 1);
            assert_eq!(
                errors[0].msg,
                format!("incomplete number in argument to {name} builtin: _")
            );
            assert_eq!(errors[0].positions, Vec::<String>::new());
            let errors = export_diagnostics(&format!("x: {name}(int, number)"));
            assert_eq!(errors.len(), 2, "{errors:?}");
            for (kind, pos) in [("int", "./x.cue:1:8"), ("number", "./x.cue:1:13")] {
                let err = errors.iter().find(|e| e.msg.ends_with(kind)).unwrap();
                assert_eq!(
                    err.msg,
                    format!("incomplete number in argument to {name} builtin: {kind}")
                );
                assert_eq!(err.positions, [pos]);
            }
        }
        let errors = export_diagnostics("x: div(1,0)");
        assert_eq!(errors[0].msg, "error in call to div: division by zero");
        assert_eq!(errors[0].positions, ["./x.cue:1:4"]);
    }

    #[test]
    fn self_operand_uses_declared_struct() {
        let errors = export_diagnostics("x: {a:1}\nx: x+1");
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].msg,
            "invalid operands {a:1} and 1 to '+' (type struct and int)"
        );
        assert_eq!(
            errors[0].positions,
            ["./x.cue:2:4", "./x.cue:1:4", "./x.cue:2:6"]
        );
    }

    #[test]
    fn length_of_pending_list_comprehension() {
        let errors =
            export_diagnostics("a: [for k,v in b {k}]\nb: {seed: 1, if len(a) == 1 {x: 1}}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "b");
        assert_eq!(
            errors[0].msg,
            "error in call to len: incomplete argument list (type list)"
        );
        assert_eq!(errors[0].positions, ["./x.cue:2:17", "./x.cue:1:4"]);

        let errors = export_diagnostics("a: [for i in [1] if len(a) == 1 {i}]");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].positions, ["./x.cue:1:21", "./x.cue:1:4"]);
    }

    #[test]
    fn comprehension_checks_length_from_other_conjuncts() {
        for other in [r#"a: ["seed"]"#, r#"a: c, c: ["seed"]"#] {
            let src = format!(
                "a: [for k,v in b {{k}}], {other}, b: {{seed: 1, if len(a) == 1 {{x: 1}}}}"
            );
            let errors = export_diagnostics(&src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(
                errors[0].msg, "incompatible list lengths (1 and 2)",
                "{src}"
            );
            assert_eq!(errors[0].positions, ["./x.cue:1:4"]);
        }
    }

    #[test]
    fn self_comprehension_reports_the_first_structural_cycle() {
        for src in [
            "x: y: x & {for k, v in y.y {(k): v}}",
            "x: y: {x, for k,v in y.y {(k):v}}",
            "x: {a:1, y: x & {for k,v in y.y {(k):v}}}, z: x.y.a",
            "x: y: x & {a:1, for k,v in y.y {(k):v}}",
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(errors[0].path, "x.y.y");
            assert_eq!(errors[0].msg, "structural cycle");
            assert_eq!(errors[0].positions, Vec::<String>::new());
        }
    }

    #[test]
    fn nested_selector_reports_both_recursive_fields() {
        let errors = export_diagnostics(
            "out: (f & {n: 1}).out\nf: {n: _, let N = n, out: {r: (f & {n: N}).out.r}}",
        );
        assert_eq!(errors.len(), 3, "{errors:?}");
        for path in ["f.out.r", "out.r"] {
            let error = errors.iter().find(|e| e.path == path).unwrap();
            assert_eq!(error.msg, "structural cycle");
            assert_eq!(error.positions, ["./x.cue:2:31"]);
        }
    }

    #[test]
    fn required_fields_conflict_with_embedded_scalars() {
        let errors = export_diagnostics("x: {1,a!:string,b!:bool}");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].msg, r#"cannot combine regular field "a" with 1"#);
        assert_eq!(errors[0].positions, ["./x.cue:1:10", "./x.cue:1:5"]);
        assert_eq!(errors[1].positions, ["./x.cue:1:20", "./x.cue:1:5"]);
        let errors = export_diagnostics("x: {int,a!:int}");
        assert_eq!(
            errors[0].msg,
            r#"cannot combine regular field "a" with {a!:int}"#
        );
        let errors = export_diagnostics("x: {>3,a!:int}");
        assert_eq!(
            errors[0].msg,
            r#"cannot combine regular field "a" with {a!:int}"#
        );
    }

    #[test]
    fn composite_bounds_validate_both_operands() {
        for (src, msg) in [
            (
                "x: =={a:1} & {a:int}",
                "invalid left-hand value to '==' (type struct): x.a: incomplete value int",
            ),
            (
                "x: !=[int] & [1]",
                "invalid right-hand value to '!=' (type list): 0: incomplete value int",
            ),
            (
                "x: !={a:1} & [1]",
                "conflicting values [1] and !={a:1} (mismatched types list and struct)",
            ),
            ("x: !=[1] & [1]", "invalid value [1] (out of bound !=[1])"),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src} {errors:?}");
            assert_eq!(errors[0].msg, msg, "{src}");
            assert_eq!(errors[0].positions[0], "./x.cue:1:4");
        }
    }

    #[test]
    fn sharing_keeps_the_resolver_that_requested_finalization() {
        let errors =
            export_diagnostics("#A:{x:1}\n#B:{x:2}\nD:*#A|#B\nc:b\nc:E\nE:D\nb:d\nd:{x:2,y:d}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "d.y");
        assert_eq!(errors[0].positions, ["./x.cue:6:3"]);
        let direct = export_diagnostics("d:{x:2,y:d}");
        assert_eq!(direct[0].positions, Vec::<String>::new());
    }

    #[test]
    fn comprehension_replays_a_selected_default_from_an_inline_list() {
        let src = r#"import "list"
_a: null | *{name:"foo"}
let xs = list.FlattenN([_a],0)
by: {for v in xs {(v.name): v}}
out: {for k,v in by {(k): v & {name:string}}}"#;
        let mut ctx = super::Context::new();
        let v = ctx.compile_str("x.cue", src).unwrap();
        assert_eq!(
            ctx.export_json(v).unwrap(),
            r#"{"by":{"foo":{"name":"foo"}},"out":{"foo":{"name":"foo"}}}"#
        );
        for source in ["(xs & _)", "(xs & __no_sharing)"] {
            let shared = src.replace("in xs", &format!("in {source}"));
            let inline = shared.replace("[_a]", r#"[null | *{name:"foo"}]"#);
            let mut ctx = super::Context::new();
            let v = ctx.compile_str("x.cue", &inline).unwrap();
            assert_eq!(
                ctx.export_json(v).unwrap(),
                r#"{"by":{"foo":{"name":"foo"}},"out":{"foo":{"name":"foo"}}}"#
            );
            let errors = export_diagnostics(&shared);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].path, "out.foo.name");
            assert_eq!(errors[0].msg, "incomplete value string");
            assert_eq!(errors[0].positions, ["./x.cue:5:37"]);
        }
    }

    #[test]
    fn flatten_selects_defaults_even_at_depth_zero() {
        let errors = export_diagnostics("import \"list\"\na: list.FlattenN([*1|2],0) & [2]");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].msg, "conflicting values 1 and 2");
        assert_eq!(errors[0].positions, ["./x.cue:2:20", "./x.cue:2:31"]);
        let errors = export_diagnostics("import \"list\"\na: list.FlattenN([*1|*2|3],0) & [3]");
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert_eq!(errors[0].msg, "2 errors in empty disjunction:");
        assert_eq!(errors[1].positions, ["./x.cue:2:20", "./x.cue:2:34"]);
        assert_eq!(errors[2].positions, ["./x.cue:2:23", "./x.cue:2:34"]);
        let mut ctx = super::Context::new();
        let v = ctx
            .compile_str(
                "x.cue",
                r#"import "list"
a: list.FlattenN([[1,...int]],0) & [[1,2]]
b: list.Repeat([*1|2],1) & [2]"#,
            )
            .unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"a":[[1,2]],"b":[2]}"#);
    }

    #[test]
    fn no_sharing_is_a_conjunct_marker() {
        let mut ctx = super::Context::new();
        let v = ctx.compile_str("x.cue", "x: __no_sharing & 4").unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"x":4}"#);
        let errors = export_diagnostics("x: len(__no_sharing)");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].msg, "no sharing");
        assert!(errors[0].path.is_empty() && errors[0].positions.is_empty());
    }

    #[test]
    fn recursive_schema_stops_at_the_validator_call() {
        let errors = export_diagnostics(
            r#"import "encoding/yaml"
z: x & __no_sharing
z: y: "{}"
x: y: yaml.Validate("{}", x)"#,
        );
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].path, "x.y");
        assert_eq!(
            errors[0].msg,
            "error in call to encoding/yaml.Validate: structural cycle"
        );
        assert_eq!(errors[1].path, "z.y");
        assert_eq!(
            errors[1].msg,
            "error in call to encoding/yaml.Validate: error in call to encoding/yaml.Validate: structural cycle"
        );
        for e in errors {
            assert_eq!(e.positions, ["./x.cue:4:7"]);
        }
    }

    #[test]
    fn shared_ancestor_cycle_belongs_to_the_direct_reference() {
        let errors = export_diagnostics("X:{a:b.a,b:X}");
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].path, "X.a");
        assert_eq!(errors[0].msg, "incomplete value _");
        assert_eq!(errors[1].path, "X.b");
        assert_eq!(errors[1].msg, "structural cycle");
        assert_eq!(errors[1].positions, Vec::<String>::new());

        let errors = export_diagnostics("y:{f:h:g,g:_}\nx:{f:_,g:f}\nz:x&y");
        let cycles: Vec<_> = errors
            .iter()
            .filter(|e| e.msg == "structural cycle")
            .collect();
        assert_eq!(cycles.len(), 1, "{errors:?}");
        assert_eq!(cycles[0].path, "z.g");
        assert_eq!(cycles[0].positions, Vec::<String>::new());
    }

    #[test]
    fn shared_cycle_keeps_the_reader_path() {
        let errors = export_diagnostics(
            r#"b: name: "sub-" + a.spec
a: spec: b.name
x: [if a.spec != "" {}]
y: [for v in x {v}]"#,
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "b.name");
        assert_eq!(errors[0].msg, "cycle with field: a.spec");
        assert_eq!(errors[0].positions, ["./x.cue:1:19"]);
    }

    #[test]
    fn recursive_scalar_reads_partial_inline_fields() {
        let errors = export_diagnostics(
            "g: {x: _, let X = x, out: {r: (X & {x: X}).out.r + 1}}\ny: (g & {x: g}).out",
        );
        assert_eq!(errors.len(), 3, "{errors:?}");
        let inner = errors.iter().find(|e| e.path == "out.r").unwrap();
        assert_eq!(inner.msg, "undefined field: out");
        assert_eq!(inner.positions, ["./x.cue:1:44", "./x.cue:1:32"]);
    }

    #[test]
    fn recursive_self_index_keeps_the_cycle_on_the_repeated_field() {
        let errors = export_diagnostics(
            r#"#T: {
    #type!: "string" | "number"
    out: type: #type
} | {
    #type!: ["list", _]
    out: {
        type: "array"
        items: (#T & {#type: #type[1]}).out
    }
}
out: (#T & {#type: ["list", ["list", "string"]]}).out"#,
        );
        assert_eq!(errors.len(), 5, "{errors:?}");
        assert_eq!(errors[2].path, "out.items.items");
        assert_eq!(errors[2].msg, "structural cycle");
        assert_eq!(errors[2].positions, ["./x.cue:8:16"]);
        assert_eq!(errors[3].msg, "4 errors in empty disjunction:");
        assert_eq!(errors[4].msg, "2 errors in empty disjunction:");
        for summary in &errors[3..] {
            assert_eq!(summary.positions, ["./x.cue:11:7"]);
        }
    }

    #[test]
    fn recursive_let_selects_smaller_inputs() {
        let template = r#"
#T: {
    #type!: "string" | "number"
    out: type: #type
} | {
    #type!: ["list", _]
    out: {
        type: "array"
        let value = #type[1]
        items: (#T & {#type: value}).out
    }
}
out: (#T & {#type: ["list", ["list", "string"]]}).out"#;
        let mut ctx = super::Context::new();
        let v = ctx.compile_str("x.cue", template).unwrap();
        assert_eq!(
            ctx.export_json(v).unwrap(),
            r#"{"out":{"type":"array","items":{"type":"array","items":{"type":"string"}}}}"#
        );
    }

    #[test]
    fn recursive_copy_follows_nested_comprehension_bindings() {
        let template = r"
#Copy: {
    param: {...}
    result: {for k, v in param {(k): (#Copy & {param: v}).result}}
} | {
    param: [...]
    result: [for v in param {(#Copy & {param: v}).result}]
} | {param: number, result: param}
foo: #Copy
foo: param: ";
        for data in [
            r#"{"a":[{"b":134}]}"#,
            "[[1]]",
            r#"{"a":{"b":1}}"#,
            r#"[{"a":[[2,3]]},{"a":[[2,3]]}]"#,
        ] {
            let mut ctx = super::Context::new();
            let v = ctx
                .compile_str("x.cue", &format!("{template}{data}"))
                .unwrap();
            assert_eq!(
                ctx.export_json(v).unwrap(),
                format!(r#"{{"foo":{{"param":{data},"result":{data}}}}}"#)
            );
        }
    }

    #[test]
    fn range_over_pending_list() {
        for (src, path, source, col) in [
            ("a: [for x in a {x}]", "a", "a", 14),
            ("a: [for x in b {x}], b: [for x in a {x}]", "b", "a", 35),
            (
                "B: a: children: [for k,v in B for _,w in v.children {k}]",
                "B.a.children",
                "v.children",
                42,
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 1, "{src}: {errors:?}");
            assert_eq!(errors[0].path, path);
            assert_eq!(
                errors[0].msg,
                format!("cannot range over {source} (incomplete type list)")
            );
            assert_eq!(errors[0].positions, [format!("./x.cue:1:{col}")]);
        }
    }

    #[test]
    fn length_from_available_list_elements() {
        for (src, expected) in [
            ("a: [len(a)]", r#"{"a":[1]}"#),
            ("a: [for x in a {x}], a: [1]", r#"{"a":[1]}"#),
            ("a: [1, ...int], b: len(a)", r#"{"a":[1],"b":1}"#),
            (
                "a: [for i in [1] if len(a) == 1 {i}], a: [1]",
                r#"{"a":[1]}"#,
            ),
            (
                "b: {seed: 1, if len(a) == 1 {x: 1}}, a: [for k,v in b {k}]",
                r#"{"b":{"seed":1,"x":1},"a":["seed"]}"#,
            ),
        ] {
            let mut ctx = super::Context::new();
            let v = ctx.compile_str("x.cue", src).unwrap();
            assert_eq!(ctx.export_json(v).unwrap(), expected, "{src}");
        }
    }

    #[test]
    fn list_argument_cycles_report_the_call_and_dependency() {
        for (call, dependency, path) in [
            ("Concat([[c]])", "c: b", "c"),
            ("Repeat([c], 0)", "c: b", "c"),
            ("Repeat([c], 2)", "c: [{k: b}]", "c.0.k"),
            ("Repeat([b], 2)", "", ""),
        ] {
            let src = format!("import \"list\"\nb: list.{call}\n{dependency}");
            let errors = export_diagnostics(&src);
            assert_eq!(
                errors.len(),
                if path.is_empty() { 1 } else { 2 },
                "{src}: {errors:?}"
            );
            let b = errors.iter().find(|e| e.path == "b").unwrap();
            let name = call.split_once('(').unwrap().0;
            assert_eq!(
                b.msg,
                format!("error in call to list.{name}: structural cycle")
            );
            assert_eq!(b.positions, ["./x.cue:2:4"]);
            if !path.is_empty() {
                let other = errors.iter().find(|e| e.path == path).unwrap();
                assert_eq!(other.msg, "structural cycle");
                assert_eq!(other.positions, b.positions);
            }
        }
        let errors = export_diagnostics("b: [c]\nc: b");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "c");
        assert_eq!(errors[0].positions, Vec::<String>::new());
        let mut ctx = super::Context::new();
        let v = ctx
            .compile_str("x.cue", "import \"list\"\nb: list.Repeat([c], 2)\nc: 1")
            .unwrap();
        assert_eq!(ctx.export_json(v).unwrap(), r#"{"b":[1,1],"c":1}"#);
    }

    #[test]
    fn builtin_cycle_uses_available_values() {
        for (src, expected) in [
            (
                "x: json.Unmarshal(json.Marshal(x))\nx: a: 5",
                r#"{"x":{"a":5}}"#,
            ),
            (
                "x: a: 5\nx: json.Unmarshal(json.Marshal(x))",
                r#"{"x":{"a":5}}"#,
            ),
            (
                "x: json.Unmarshal(y)\ny: json.Marshal(x)\ny: \"5\"",
                r#"{"x":5,"y":"5"}"#,
            ),
            (
                "x: json.Unmarshal(y)\ny: json.Marshal(x)\nx: 4",
                r#"{"x":4,"y":"4"}"#,
            ),
            (
                "x: []\ny: json.Marshal(x)\nx: json.Unmarshal(y)",
                r#"{"x":[],"y":"[]"}"#,
            ),
            (
                "x: a: 1\ny: json.Marshal(x)\nx: json.Unmarshal(y)\ny: \"{}\"",
                r#"{"x":{"a":1},"y":"{}"}"#,
            ),
        ] {
            let mut ctx = super::Context::new();
            let v = ctx
                .compile_str("x.cue", &format!("import \"encoding/json\"\n{src}"))
                .unwrap();
            assert_eq!(ctx.export_json(v).unwrap(), expected, "{src}");
        }
    }

    #[test]
    fn builtin_cycle_keeps_call_locations() {
        for (src, name) in [
            (
                "import \"strings\"\nx: strings.ToLower(y)\ny: strings.ToUpper(x)",
                "strings.ToLower",
            ),
            (
                "import \"encoding/json\"\nx: json.Unmarshal(y)\ny: json.Marshal(x)",
                "encoding/json.Unmarshal",
            ),
        ] {
            let errors = export_diagnostics(src);
            assert_eq!(errors.len(), 2, "{errors:?}");
            let x = errors.iter().find(|e| e.path == "x").unwrap();
            let y = errors.iter().find(|e| e.path == "y").unwrap();
            assert_eq!(
                x.msg,
                format!("error in call to {name}: non-concrete value _")
            );
            assert_eq!(x.positions, ["./x.cue:2:4"]);
            assert_eq!(y.msg, "incomplete value _");
            assert_eq!(y.positions, ["./x.cue:3:4"]);
        }
    }

    #[test]
    fn builtin_cycle_preserves_argument_errors() {
        for (src, msg, positions) in [
            (
                "x: json.Unmarshal(json.Marshal(x))\nx: a: int",
                "cannot convert incomplete value \"int\" to JSON",
                &["./x.cue:2:19", "./x.cue:3:7"][..],
            ),
            (
                "x: json.Marshal(x)",
                "non-concrete argument 0",
                &["./x.cue:2:4"],
            ),
        ] {
            let errors = export_diagnostics(&format!("import \"encoding/json\"\n{src}"));
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(
                errors[0].msg,
                format!("error in call to encoding/json.Marshal: {msg}")
            );
            assert_eq!(errors[0].positions, positions);
        }
        let errors = export_diagnostics(
            "import \"strings\"\nx: strings.Join(y,\",\")\ny: strings.Split(x,\",\")",
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].msg, "cycle error");
        assert_eq!(errors[0].positions, Vec::<String>::new());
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
    #[test]
    fn yaml_tags_and_positions() {
        let mut ctx = super::Context::new();
        let src = "f: \"x\" @yaml(,tag=\"!F\")\nd: {\"y\", @yaml(,tag=\"!D\")}\n\
                   e: {\"z\", @yaml(,tag=\"!D\")} @yaml(,tag=\"!E\")\nr: s: 1\n";
        let v = ctx.compile_str("x.cue", src).unwrap();
        let e = ctx.export(v).unwrap();
        let tags = ctx.yaml_tags(v, &e).unwrap();
        assert_eq!(
            tags,
            [
                (vec![0], "!F".to_owned()),
                (vec![1], "!D".to_owned()),
                (vec![2], "!E".to_owned()),
            ]
        );
        let c = ctx
            .compile_str("y.cue", "a: \"x\" @yaml(,tag=\"!A\") @yaml(,tag=\"!B\")\n")
            .unwrap();
        let e = ctx.export(c).unwrap();
        assert_eq!(
            ctx.yaml_tags(c, &e).unwrap_err().to_string(),
            "yaml: conflicting tags \"!A\" and \"!B\":\n    ./y.cue:1:25"
        );
        // Leading attributes of a file without a package clause tag the file's value.
        let f = ctx
            .compile_str("z.cue", "@yaml(,tag=\"!Doc\")\na: 1\n")
            .unwrap();
        let e = ctx.export(f).unwrap();
        assert_eq!(ctx.yaml_tags(f, &e).unwrap(), [(vec![], "!Doc".to_owned())]);
        assert_eq!(ctx.position(v, "r.s").as_deref(), Some("./x.cue:4:4"));
    }
}
