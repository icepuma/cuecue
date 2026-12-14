//! The evaluation engine: owns the program, interner, builtin registry and value store, and
//! drives evaluation of vertices.
//!
//! Evaluation of a vertex has two phases (see `README.md` for the full design):
//!
//! 1. **Expand** (`unify.rs`): process the vertex's conjuncts. Struct literals insert arcs (each
//!    arc gets the field's value as a conjunct, unevaluated); references copy the target's
//!    conjuncts; scalars meet into the vertex's scalar state; disjunctions and comprehensions are
//!    collected and processed once the rest is known. Conjuncts that need information that is not
//!    available yet (a field of a vertex that is itself being expanded) are retried until no more
//!    progress is made.
//! 2. **Finalize** (`finalize.rs`): expand, then finalize every regular arc, recursively.
//!
//! Lookups only expand, so evaluation is lazy: a reference evaluates exactly the vertices on its
//! path.

mod admission;
mod arith;
mod builtinsig;
mod call;
pub(crate) mod closedness;
mod comprehension;
mod debug;
mod disjunction;
mod entitlement;
mod expr;
mod fields;
mod finalize;
mod func;
mod funcsig;
mod list;
mod order;
mod print;
mod reads;
pub use reads::FieldReads;
mod resolve;
mod scalar;
mod sched;
mod share;
mod stats;
mod unify;
mod witness;

use std::sync::Arc;

use crate::builtin::Registry;
use crate::error::Bottom;
use crate::hash::FxMap;
use crate::ir::{ExprId, LetId, PkgId, Pos, Program};
use crate::label::{Interner, Label};
use crate::store::{ConjExpr, Conjunct, Env, EnvId, Store, VertexId};
use crate::value::Value;

pub(crate) use closedness::{Closing, Groups};
pub(crate) use unify::NodeCtx;

/// A package known to the engine.
#[derive(Debug, Clone)]
pub(crate) struct PkgEntry {
    pub(crate) imported: bool,
    pub(crate) path: String,
    /// Compiled files (struct literal expressions); empty for builtin-only packages.
    pub(crate) files: Vec<ExprId>,
    /// Index of the builtin package in the registry, if any.
    pub(crate) builtin: Option<usize>,
    /// The scope hidden labels of the package are qualified with.
    pub(crate) scope: String,
    /// The package value, created on first use.
    pub(crate) root: Option<VertexId>,
    /// Enclosing environments, independent of the package's own fields.
    pub(crate) outer: Option<EnvId>,
    pub(crate) infer_builtins: bool,
    /// Values unified into the package value besides its files.
    pub(crate) values: Vec<VertexId>,
}

pub(crate) const VERTEX_LIMIT: &str = "evaluation vertex budget exhausted";

/// Limits for one evaluation.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Maximum number of evaluation steps (conjuncts processed).
    pub max_steps: u64,
    /// Maximum nesting of vertex evaluation.
    pub max_depth: u32,
    /// Maximum number of vertices (bounds memory).
    pub max_vertices: usize,
}

impl Default for Limits {
    /// No limits, as Go has none: evaluation runs as long as it needs, and the stack grows
    /// (see [`grow_stack`]). Hosts evaluating untrusted input opt in to budgets.
    fn default() -> Self {
        Limits {
            max_steps: u64::MAX,
            max_depth: u32::MAX,
            max_vertices: usize::MAX,
        }
    }
}

/// Optional limits on evaluation arenas and individual values. These do
/// not limit total process memory or the input source. All limits are inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SizeLimits {
    /// Reserved bytes in the vertex and environment buffers. The evaluator
    /// checks capacity at evaluation boundaries, including after buffer growth.
    /// Separately allocated payloads and the compiled program are excluded.
    pub max_arena_bytes: usize,
    /// UTF-8 bytes in one string, or raw bytes in one byte sequence.
    pub max_string_bytes: usize,
    /// Elements of one list.
    pub max_list_len: usize,
    /// Distinct declared fields of one struct, including constraints and definitions.
    pub max_struct_fields: usize,
}

impl Default for SizeLimits {
    fn default() -> Self {
        Self {
            max_arena_bytes: usize::MAX,
            max_string_bytes: usize::MAX,
            max_list_len: usize::MAX,
            max_struct_fields: usize::MAX,
        }
    }
}

/// Runs `f`, first moving to a fresh stack segment if little stack is left. Go evaluates on
/// a growable goroutine stack; the recursive parts of evaluation, export and printing run
/// through this so input Go evaluates does not overflow ours.
pub fn grow_stack<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, f)
}

/// The evaluation engine.
#[derive(Debug, Clone)]
pub struct Engine {
    tracking: Option<Box<reads::Tracking>>,
    pub(crate) prog: Program,
    pub(crate) int: Interner,
    /// The host registry before transferred graphs add private packages and functions.
    pub(crate) host_registry: Arc<Registry>,
    pub(crate) registry: Arc<Registry>,
    pub(crate) pkgs: Vec<PkgEntry>,
    pub(crate) store: Store,
    pub(crate) groups: Groups,
    /// Go's `containments`: for each `DefId`, its parent and position (index 0 is none).
    pub(crate) defs: Vec<(u32, crate::ir::Pos)>,
    let_memo: FxMap<(EnvId, LetId), VertexId>,
    /// An independent computation of a failed or running let arc, and whether
    /// it replaced a provisional cycle (Go's letCacheEntry).
    let_cache: FxMap<VertexId, (VertexId, bool)>,
    /// The vertices of `let` declarations (Go's let labels, `Feature.IsLet`).
    pub(crate) let_vertices: crate::hash::FxSet<VertexId>,
    regexes: FxMap<Arc<str>, Result<regex::Regex, String>>,
    pub(crate) limits: Limits,
    pub(crate) size_limits: SizeLimits,
    pub(crate) cancellation: Option<crate::CancelToken>,
    /// Go's `cuedebug.Config.SortFields`: struct fields in name order, not source order.
    pub(crate) sort_fields: bool,
    steps: u64,
    depth: u32,
    /// Reads blocked on a vertex still expanding, or on one of its fields.
    /// A failed evaluation can resume only when a dependency becomes available.
    pub(crate) cycle_waits: FxMap<VertexId, unify::CycleWait>,
    pub(crate) blocked_reads: Vec<(VertexId, Option<Label>)>,
    /// The disjuncts being expanded, per vertex whose disjunction they belong to (innermost
    /// last). Each overlay retains its original vertex for reference identity.
    /// Each active alternative stores its owner’s evaluation depth.
    pub(crate) disjunct_of: FxMap<VertexId, Vec<(VertexId, usize)>>,
    /// Last comprehension firing id handed out.
    pub(crate) next_comp: u32,
    /// The running comprehension and its position if the scheduler forced it.
    running_comp: Option<(VertexId, Pos, crate::ir::ExprId)>,
    /// Readers keep their original field set across live updates. The
    /// store reuses the same arc IDs when expanding a parent again.
    frozen_fields: FxMap<VertexId, fields::FrozenFields>,
    pub(crate) trials: Vec<comprehension::Trial>,
    /// Counts reads that Go's scheduler would wait on (a field not there yet in a value
    /// still being evaluated, a value still in progress): a task that read none fails
    /// rather than waits (`runTask`).
    pub(crate) waits: u64,
    /// The vertex of the last such read.
    pub(crate) wait_target: Option<crate::store::VertexId>,
    /// While a vertex's waiting comprehensions are forced (Go's `unblockTasks`).
    pub(crate) unblocking: Option<crate::engine::comprehension::Unblock>,
    /// Counts lookups that met such a pending arc (`cyclic reference to field`).
    pub(crate) pending_hits: u64,
    /// Vertices whose conjuncts are being unified into another (`add_vertex`), innermost
    /// last: unifying one again while that runs is a cycle through values
    /// (`total: list.Sum([for v in s {v}])` inside `s`).
    pub(crate) copying: Vec<crate::store::VertexId>,
    /// Destination and source of a synchronous field or pattern notification.
    notifying: Option<(VertexId, VertexId)>,
    /// The nodes of reference chains (Go's `RefNode`s), indexed by [`crate::store::RefId`];
    /// index 0 is the empty chain.
    pub(crate) refs: Vec<crate::store::RefNode>,
    /// Reference chain of the active cyclic conjunct (Go's `OpContext.ci`).
    pub(crate) cycle_refs: Option<crate::store::RefId>,
    /// The state of vertices one of whose tasks is evaluating, innermost last (see
    /// `sched.rs`): Go's `nodeContext` is shared, so a lookup can run the tasks not started.
    pub(crate) parked: Vec<crate::engine::unify::NodeCtx>,
    /// Tasks parked before descent into the current fields (Go's evalDepth).
    field_start: usize,
    /// Go's evalDepth increases while processing child fields.
    field_depth: usize,
    /// Source of the builtin currently reading its arguments.
    builtin_source: Pos,
    /// Resolver that requested completion of a shared target.
    sharing_source: Pos,
    /// Disjunctions suspended until a product supplies its scalar.
    scalar_readers: FxMap<VertexId, Vec<unify::NodeCtx>>,
    /// Tasks run in Go's `attemptOnly` mode: by a lookup, ahead of their turn.
    pub(crate) attempt_only: bool,
    /// The last lookup that found nothing yet without an error (Go's `nil` arc in
    /// `attemptOnly` mode, see `lookup_arc`).
    pub(crate) nil_lookup: Option<Arc<crate::error::Bottom>>,
    /// The predeclared range whose parts are being added (see [`Program::ranges`]).
    pub(crate) cur_range: Option<crate::ir::ExprId>,
    /// The strongest closing of the values spread into a vertex (Go's `embedClosedness`).
    pub(crate) embed_closing: crate::hash::FxMap<VertexId, closedness::Closing>,
    /// Vertices being printed for a message (Go's `debug.printer.stack`).
    pub(crate) printing: Vec<VertexId>,
    /// Set when the budget is exhausted; evaluation then fails fast.
    exhausted: Option<&'static str>,
    /// All imports into a stopped engine share one diagnostic vertex.
    pub(crate) import_error: Option<VertexId>,
    /// The id of the last call started.
    pub(crate) next_call: u32,
    /// Successful calls, shared by re-evaluations in the same environment.
    call_results: FxMap<(ExprId, EnvId, std::sync::Arc<crate::value::FuncValue>), Value>,
    /// The validator call being run (Go's `OpContext.src` in `validateWithBuiltin`): where
    /// the errors its `Validate` makes are.
    pub(crate) validator_src: crate::ir::Pos,
    /// The reference being evaluated as an operand by Go's unifyNode.
    operand_source: Option<(VertexId, crate::ir::Pos)>,
    /// Go's inValidator and inDetached apply to nested operands too.
    in_bottom_check: bool,
    in_for_source: bool,
    /// A builtin is validating a `cue.Value` in a fresh Go `OpContext`. Errors
    /// added to that context separately from the vertex stay local to it.
    pub(crate) value_validation: bool,
    /// Whether a vertex was made part of a call ([`crate::store::CallPart`]).
    pub(crate) call_parts: bool,
    /// The calls each environment created for a call belongs to, innermost last (see
    /// `func.rs`). It grows for the whole evaluation, a few entries per call.
    pub(crate) env_chains: FxMap<EnvId, std::sync::Arc<[func::CallFrame]>>,
    /// Function literals whose defaults are checked once the vertex has completed its
    /// arcs, with the vertex holding the function (Go's `funcDefaultChecks`).
    pub(crate) default_checks: FxMap<VertexId, Vec<(crate::value::FuncType, VertexId)>>,
    /// The state of the outermost coverage comparison of function signatures (see
    /// `admission.rs`).
    pub(crate) admission: Option<Box<admission::Admission>>,
    /// Literals and closures whose defaults were checked (Go's `funcDefaultsChecked`).
    pub(crate) defaults_checked: crate::hash::FxSet<crate::value::FuncType>,
    /// Source names used for ordering diagnostic positions.
    pub(crate) file_names: FxMap<u32, String>,
    // Source metadata belongs to the engine: a builtin may lend it to a
    // new facade. The evaluator does not depend on the loader's file types.
    pub(crate) host_sources: Option<Arc<dyn std::any::Any + Send + Sync>>,
    /// Sources builtins decoded values from (see [`Engine::decoded_file`]): name and text.
    pub(crate) decoded: Vec<(String, Arc<str>)>,
    decoded_ids: FxMap<(String, Arc<str>), u32>,
    /// Go's evaluation statistics (see `stats.rs`).
    pub(crate) stats: stats::Counter,
}

/// The first file id of decoded sources (see [`Engine::decoded_file`]).
pub(crate) const DECODED_FILES: u32 = 1 << 31;

impl Engine {
    pub fn new(registry: Arc<Registry>) -> Engine {
        Engine {
            tracking: None,
            prog: Program::default(),
            int: Interner::default(),
            host_registry: Arc::clone(&registry),
            registry,
            pkgs: Vec::new(),
            store: Store::default(),
            groups: Groups::default(),
            defs: vec![(0, crate::ir::Pos::NONE)],
            next_comp: 0,
            running_comp: None,
            frozen_fields: FxMap::default(),
            trials: Vec::new(),
            waits: 0,
            wait_target: None,
            pending_hits: 0,
            unblocking: None,
            copying: Vec::new(),
            notifying: None,
            refs: vec![crate::store::RefNode {
                x: crate::ir::ExprId(0),
                arc: crate::store::VertexId(0),
                node: crate::store::VertexId(0),
                next: crate::store::RefId(0),
                depth: 0,
            }],
            cycle_refs: None,
            parked: Vec::new(),
            field_start: 0,
            field_depth: 0,
            builtin_source: Pos::NONE,
            sharing_source: Pos::NONE,
            scalar_readers: FxMap::default(),
            attempt_only: false,
            nil_lookup: None,
            cur_range: None,
            embed_closing: crate::hash::FxMap::default(),
            printing: Vec::new(),
            cycle_waits: FxMap::default(),
            blocked_reads: Vec::new(),
            disjunct_of: FxMap::default(),
            let_memo: FxMap::default(),
            let_cache: FxMap::default(),
            let_vertices: crate::hash::FxSet::default(),
            regexes: FxMap::default(),
            limits: Limits::default(),
            size_limits: SizeLimits::default(),
            cancellation: None,
            sort_fields: false,
            steps: 0,
            depth: 0,
            exhausted: None,
            import_error: None,
            next_call: 0,
            call_results: FxMap::default(),
            validator_src: crate::ir::Pos::NONE,
            operand_source: None,
            in_bottom_check: false,
            in_for_source: false,
            value_validation: false,
            call_parts: false,
            env_chains: FxMap::default(),
            default_checks: FxMap::default(),
            defaults_checked: crate::hash::FxSet::default(),
            admission: None,
            file_names: FxMap::default(),
            host_sources: None,
            decoded: Vec::new(),
            decoded_ids: FxMap::default(),
            stats: stats::Counter::default(),
        }
    }

    /// The file id of source `src` named `name`, which a builtin decoded values from (Go's
    /// builtins that return an AST parsed from data, such as `json.Unmarshal`'s, whose
    /// positions are in a file named "json").
    pub(crate) fn decoded_file(&mut self, name: &str, src: &str) -> u32 {
        let key = (name.to_owned(), Arc::<str>::from(src));
        if let Some(&id) = self.decoded_ids.get(&key) {
            return id;
        }
        let id = DECODED_FILES + u32::try_from(self.decoded.len()).unwrap_or(0);
        self.file_names.insert(id, name.to_owned());
        self.decoded.push(key.clone());
        self.decoded_ids.insert(key, id);
        id
    }

    /// The root vertex of a package, created on first use.
    pub(crate) fn pkg_root(&mut self, p: PkgId) -> VertexId {
        let idx = p.0 as usize;
        if let Some(r) = self.pkgs.get(idx).and_then(|e| e.root) {
            return r;
        }
        let root = self.store.new_vertex(Label::index(0), None);
        self.store.vm(root).arc_type = crate::ir::ArcType::Member;
        if let Some(entry) = self.pkgs.get(idx).cloned() {
            // The file struct creates the package frame when it is evaluated.
            // Its input environment is the enclosing scope.
            let env = entry.outer.unwrap_or_else(|| self.new_env(None, root));
            if let Some(b) = entry.builtin {
                // Go evaluates a builtin package in an `OpContext` of its own.
                self.stat_detached(root);
                self.install_builtin_pkg(root, b, env);
            }
            for f in entry.files {
                self.store.vm(root).conjuncts.push(Conjunct {
                    expr: ConjExpr::Expr(f),
                    env,
                    close: crate::store::CloseCtx::default(),
                });
            }
            for v in entry.values {
                self.store.vm(root).conjuncts.push(Conjunct {
                    expr: ConjExpr::value(crate::value::Value::Vertex(v)),
                    env,
                    close: crate::store::CloseCtx::default(),
                });
            }
            self.pkgs[idx].root = Some(root);
            if entry.builtin.is_some() {
                self.seal_builtin_pkg(root);
            }
        }
        root
    }

    // Host limits apply across alternatives. A CUE disjunction or bottom
    // comparison must not turn a failed budget check into a successful result.
    pub(crate) fn stop_reason(&self) -> Option<&'static str> {
        self.exhausted.or_else(|| {
            if self.store.vertices.len() > self.limits.max_vertices {
                return Some(VERTEX_LIMIT);
            }
            if self.size_limits.max_arena_bytes != usize::MAX
                && self.store.arena_bytes() > self.size_limits.max_arena_bytes
            {
                return Some("evaluation arena byte limit exceeded");
            }
            self.cancellation
                .as_ref()
                .is_some_and(crate::CancelToken::is_cancelled)
                .then_some("evaluation cancelled")
        })
    }

    pub(crate) fn stop(&mut self, message: &'static str) -> Arc<Bottom> {
        Bottom::eval(*self.exhausted.get_or_insert(message)).arc()
    }

    pub(crate) fn check_host_limits(&self) -> Result<(), Arc<Bottom>> {
        if let Some(reason) = self.stop_reason() {
            return Err(Bottom::eval(reason).arc());
        }
        Ok(())
    }

    pub(crate) fn check_string_size(&mut self, n: usize) -> Result<(), Arc<Bottom>> {
        if n > self.size_limits.max_string_bytes {
            return Err(self.stop("string byte limit exceeded"));
        }
        Ok(())
    }

    pub(crate) fn check_list_size(&mut self, n: usize) -> Result<(), Arc<Bottom>> {
        if n > self.size_limits.max_list_len {
            return Err(self.stop("list length limit exceeded"));
        }
        Ok(())
    }

    pub(crate) fn check_struct_size(&mut self, n: usize) -> Result<(), Arc<Bottom>> {
        if n > self.size_limits.max_struct_fields {
            return Err(self.stop("struct field limit exceeded"));
        }
        Ok(())
    }

    pub(crate) fn check_scalar_size(&mut self, val: &Value) -> Result<(), Arc<Bottom>> {
        match val {
            Value::Str(s) => self.check_string_size(s.len()),
            Value::Bytes(b) => self.check_string_size(b.len()),
            _ => Ok(()),
        }
    }

    /// Counts a step; returns an error once the budget is exhausted.
    pub(crate) fn step(&mut self) -> Result<(), Arc<Bottom>> {
        self.check_host_limits()?;
        if self.steps >= self.limits.max_steps {
            return Err(self.stop("evaluation step budget exhausted"));
        }
        self.steps += 1;
        Ok(())
    }

    pub(crate) fn enter(&mut self) -> Result<(), Arc<Bottom>> {
        self.check_host_limits()?;
        if self.depth >= self.limits.max_depth {
            return Err(self.stop("evaluation depth budget exhausted"));
        }
        self.depth += 1;
        Ok(())
    }

    pub(crate) fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Starts expanding disjunct `d` of vertex `v`: until [`Engine::leave_disjunct`],
    /// selectors inside `d` can read its fields (`A: b: A.c, A: null | {c: 1}`).
    pub(crate) fn enter_disjunct(&mut self, v: VertexId, d: VertexId) {
        self.disjunct_of
            .entry(v)
            .or_default()
            .push((d, self.field_depth));
    }

    /// Ends the innermost [`Engine::enter_disjunct`] of `v`.
    pub(crate) fn leave_disjunct(&mut self, v: VertexId) {
        if let Some(s) = self.disjunct_of.get_mut(&v) {
            s.pop();
            if s.is_empty() {
                self.disjunct_of.remove(&v);
            }
        }
    }

    /// Go's deref uses the underlying vertex of an active overlay for
    /// identity comparisons. It does not expose a speculative value.
    pub(crate) fn underlying(&self, mut v: VertexId) -> VertexId {
        while self.store.v(v).is_disjunct
            && let Some(parent) = self.store.v(v).parent
            && self
                .disjunct_of
                .get(&parent)
                .and_then(|ds| ds.last())
                .is_some_and(|&(active, _)| active == v)
        {
            v = parent;
        }
        v
    }

    /// Walks `up` environments up from `env`.
    pub(crate) fn env_up(&self, mut env: EnvId, up: u32) -> EnvId {
        for _ in 0..up {
            match self.store.env(env).up {
                Some(e) => env = e,
                None => break,
            }
        }
        env
    }

    pub(crate) fn new_env(&mut self, up: Option<EnvId>, vertex: VertexId) -> EnvId {
        self.store.new_env(Env {
            up,
            vertex,
            label: None,
        })
    }

    /// The vertex holding the value of a `let`, created once per environment.
    pub(crate) fn let_vertex(&mut self, env: EnvId, id: LetId) -> VertexId {
        if let Some(&v) = self.let_memo.get(&(env, id)) {
            return v;
        }
        let v = self.new_let_vertex(env, id);
        self.let_memo.insert((env, id), v);
        v
    }

    fn new_let_vertex(&mut self, env: EnvId, id: LetId) -> VertexId {
        let parent = self.store.env(env).vertex;
        let v = self.store.new_vertex(Label::index(0), Some(parent));
        let label = Label::ident(&mut self.int, self.prog.let_name(id), "");
        self.store.vm(v).extra().let_label = Some(label);
        let vx = self.store.vm(v);
        vx.arc_type = crate::ir::ArcType::Member;
        vx.is_disjunct = true;
        vx.conjuncts = vec![Conjunct {
            expr: ConjExpr::Expr(self.prog.let_expr(id)),
            env,
            close: crate::store::CloseCtx::default(),
        }];
        self.let_vertices.insert(v);
        v
    }

    /// A temporary vertex holding one conjunct.
    pub(crate) fn temp_vertex(&mut self, expr: ConjExpr, env: EnvId) -> VertexId {
        let v = self.store.new_vertex(Label::index(0), None);
        let vx = self.store.vm(v);
        vx.arc_type = crate::ir::ArcType::Member;
        vx.conjuncts = vec![Conjunct {
            expr,
            env,
            close: crate::store::CloseCtx::default(),
        }];
        v
    }

    /// A finished vertex holding a value (used for builtin results and bindings).
    pub(crate) fn value_vertex(&mut self, value: Value) -> VertexId {
        if let Value::Vertex(v) = value {
            return v;
        }
        let env = self.root_env();
        self.temp_vertex(ConjExpr::value(value), env)
    }

    /// An environment with no scope, for values that do not refer to anything.
    pub(crate) fn root_env(&mut self) -> EnvId {
        if self.store.envs.is_empty() {
            let v = self.store.new_vertex(Label::index(0), None);
            return self.new_env(None, v);
        }
        EnvId(0)
    }

    /// Returns a compiled regular expression (cached).
    pub(crate) fn regex(&mut self, pattern: &Arc<str>) -> Result<&regex::Regex, String> {
        if !self.regexes.contains_key(pattern) {
            let r = regex::Regex::new(pattern).map_err(|e| regex_error(pattern, &e.to_string()));
            self.regexes.insert(pattern.clone(), r);
        }
        match self.regexes.get(pattern) {
            Some(Ok(r)) => Ok(r),
            Some(Err(e)) => Err(e.clone()),
            None => Err("regex cache".into()),
        }
    }

    /// The path of labels from the package root to `v`, skipping disjunct and let vertices.
    pub fn path_of(&self, v: VertexId) -> Vec<Label> {
        let mut out = Vec::new();
        let mut cur = Some(v);
        while let Some(c) = cur {
            let vx = self.store.v(c);
            if vx.parent.is_some() && !vx.is_disjunct {
                out.push(vx.label);
            }
            cur = vx.parent;
        }
        out.reverse();
        out
    }

    /// The path Go gives an error that arises in `v` (`errNode`): an inline value such as
    /// `(x & {a: 1}).a` is not rooted, so the path is relative to it.
    pub(crate) fn err_path(&self, v: VertexId) -> Vec<Label> {
        let mut out = Vec::new();
        let mut cur = Some(v);
        while let Some(c) = cur {
            let vx = self.store.v(c);
            if vx.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                break;
            }
            if let Some(l) = vx.extra.as_ref().and_then(|e| e.let_label) {
                out.push(l);
            } else if vx.parent.is_some() && !vx.is_disjunct {
                out.push(vx.label);
            }
            cur = vx.parent;
        }
        out.reverse();
        out
    }

    /// For `v` at or under a part of a function call: the path of an error there relative
    /// to the call site (see [`crate::store::CallPart`]).
    pub(crate) fn call_rel_path(&self, v: VertexId) -> Option<Vec<Label>> {
        if !self.call_parts {
            return None;
        }
        let mut out = Vec::new();
        let mut cur = Some(v);
        while let Some(c) = cur {
            let vx = self.store.v(c);
            match vx.extra.as_ref().and_then(|e| e.call_part) {
                Some(crate::store::CallPart::Result) => {
                    out.reverse();
                    return Some(out);
                }
                Some(crate::store::CallPart::Args) => return Some(Vec::new()),
                None => {}
            }
            if vx.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                return None;
            }
            if vx.parent.is_some() && !vx.is_disjunct {
                out.push(vx.label);
            }
            cur = vx.parent;
        }
        None
    }

    /// Go's `NewRequiredNotPresentError` for the required field `a`: at its declarations, and
    /// at the structs of its parent that do not declare it, unless they belong to a schema.
    pub(crate) fn required_not_present(&self, a: VertexId) -> Bottom {
        let mut b = Bottom::incomplete("field is required but not present");
        let ax = self.store.v(a);
        let label = ax.label;
        if let Some(p) = ax.parent {
            let mut in_def = false;
            let mut cur = Some(p);
            while let Some(c) = cur {
                let cx = self.store.v(c);
                in_def |= cx.label.is_def();
                cur = cx.parent;
            }
            if !in_def {
                let structs = (self.store.v(p).extra.as_ref()).map_or(&[][..], |e| &e.structs);
                for s in structs {
                    if !s.from_def && !self.declares_field(s.sid, label) {
                        b = b.at(self.prog.pos(s.lit));
                    }
                }
            }
        }
        // Go adds the declarations that are required fields (`x?: int` next to `x!: 5` is
        // not one).
        let structs = (ax.parent.and_then(|p| self.store.v(p).extra.as_ref()))
            .map_or(&[][..], |e| &e.structs);
        for c in &ax.conjuncts {
            if let ConjExpr::Expr(e) = c.expr
                && structs
                    .iter()
                    .any(|s| self.declares_required(s.sid, label, e))
            {
                b = b.at(self.prog.label_pos(e));
            }
        }
        b
    }

    /// Whether the struct literal `sid` declares `label` as a required field of value `e`.
    fn declares_required(&self, sid: crate::ir::StructId, label: Label, e: ExprId) -> bool {
        use crate::ir::{Decl, Ir};
        let nested = |x: ExprId| match self.prog.ir(x) {
            Ir::Struct(s) => self.declares_required(*s, label, e),
            _ => false,
        };
        self.prog.strukt(sid).decls.iter().any(|d| match d {
            Decl::Field {
                label: l,
                arc,
                value,
            } => *l == label && *value == e && *arc == crate::ir::ArcType::Required,
            Decl::Embed(x) => nested(*x),
            Decl::Comprehension(c) => nested(c.body) || c.fallback.is_some_and(nested),
            _ => false,
        })
    }

    /// Whether the struct literal `sid` declares `label`, also in embedded struct literals
    /// and comprehension bodies (Go's `declaresField`).
    fn declares_field(&self, sid: crate::ir::StructId, label: Label) -> bool {
        use crate::ir::{Decl, Ir};
        let nested = |e: ExprId| match self.prog.ir(e) {
            Ir::Struct(s) => self.declares_field(*s, label),
            _ => false,
        };
        self.prog.strukt(sid).decls.iter().any(|d| match d {
            Decl::Field { label: l, .. } => *l == label,
            Decl::Embed(e) => nested(*e),
            Decl::Comprehension(c) => nested(c.body) || c.fallback.is_some_and(nested),
            _ => false,
        })
    }

    /// Formats a path like `a.b.0."c-d"`.
    pub fn path_string(&self, path: &[Label]) -> String {
        path.iter()
            .map(|l| l.selector(&self.int))
            .collect::<Vec<_>>()
            .join(".")
    }

    /// The position of the value of `v` as Go's `Pos(v.Value())`: that of its single basic
    /// type (Go's `getValidators`: `BasicType{Src: n.kindExpr.Source()}`) or constraint, none
    /// for a conjunction of several or a disjunction (Go's evaluated `Disjunction` has no
    /// `Src`).
    pub(crate) fn value_pos(&self, v: VertexId) -> Vec<Pos> {
        let x = self.store.v(v);
        if x.is_disjunction {
            return Vec::new();
        }
        let cs = x.constraints();
        let implied = (cs.iter()).fold(crate::kind::Kind::TOP, |k, (c, _)| {
            k & self.constraint_kind(c)
        });
        let basic = cs.is_empty() || x.kind != implied;
        match (cs, basic) {
            ([(_, p)], false) => vec![*p],
            // The aggregate has no source, even if its elements do.
            ([], true) if matches!(x.kind_expr, crate::store::KindExpr::Terms(_)) => Vec::new(),
            ([], true) if !x.kind_pos.is_none() => vec![x.kind_pos],
            ([], true) => x.pos.first().copied().into_iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The positions Go reports for a vertex named in a message (`appendNodePositions`): its
    /// scalar's, then those of its conjuncts, through conjuncts that are vertices themselves.
    pub(crate) fn node_positions(&self, v: VertexId) -> Vec<Pos> {
        let mut out = Vec::new();
        let mut seen = Vec::new();
        self.add_node_positions(v, &mut out, &mut seen);
        out
    }

    fn add_node_positions(&self, v: VertexId, out: &mut Vec<Pos>, seen: &mut Vec<VertexId>) {
        if seen.contains(&v) {
            return;
        }
        seen.push(v);
        let x = self.store.v(v);
        if !x.scalar_pos.is_none() {
            out.push(x.scalar_pos);
        }
        if x.conjuncts.is_empty() {
            out.extend_from_slice(&x.pos);
        }
        for c in &x.conjuncts {
            match &c.expr {
                ConjExpr::Expr(e) => out.push(self.prog.pos(*e)),
                ConjExpr::Value(crate::value::Value::Vertex(w), _) => {
                    self.add_node_positions(*w, out, seen);
                }
                ConjExpr::Value(_, pos) => {
                    if !pos.is_none() {
                        out.push(*pos);
                    }
                }
            }
        }
    }

    /// A surviving alternative of a collapsed disjunction still uses its original
    /// conjuncts. Only a default selected from a live disjunction strips them.
    pub(crate) fn is_selected_default(&self, v: VertexId) -> bool {
        let x = self.store.v(v);
        x.has_choices() && x.parent.is_some_and(|p| self.store.v(p).is_disjunction)
    }

    pub(crate) fn incomplete_conjunct_positions(&self, v: VertexId) -> Vec<Pos> {
        if self.is_selected_default(v) {
            self.default_conjunct_positions(v)
        } else {
            self.conjunct_positions(v)
        }
    }

    /// Go's stripNonDefaults collapses a disjunction with one default
    /// into its default term.
    pub(crate) fn single_default_term(&self, e: crate::ir::ExprId) -> crate::ir::ExprId {
        if let crate::ir::Ir::Disjunction {
            elems,
            has_defaults: true,
        } = self.prog.ir(e)
        {
            let mut defaults = elems.iter().filter(|(_, d)| *d);
            if let (Some(&(term, _)), None) = (defaults.next(), defaults.next()) {
                return term;
            }
        }
        e
    }

    /// The positions of the conjuncts retained by Go's Vertex.Default.
    pub(crate) fn default_conjunct_positions(&self, v: VertexId) -> Vec<Pos> {
        self.store
            .v(v)
            .conjuncts
            .iter()
            .filter_map(|c| match c.expr {
                ConjExpr::Expr(e) => Some(self.prog.pos(self.single_default_term(e))),
                ConjExpr::Value(_, pos) => (!pos.is_none()).then_some(pos),
            })
            .collect()
    }

    /// Go's validator.validate takes the conjunct returned by `SingleConjunct`.
    /// That search stops at the second leaf, returning the last leaf visited.
    pub(crate) fn shared_position(&self, v: VertexId) -> Option<Pos> {
        let x = self.store.v(v);
        if !x.shared {
            return None;
        }
        let c = x.conjuncts.get(1).or_else(|| x.conjuncts.first())?;
        match c.expr {
            ConjExpr::Expr(e) => Some(self.prog.pos(e)),
            ConjExpr::Value(_, pos) => (!pos.is_none()).then_some(pos),
        }
    }

    /// Positions of the conjuncts of `v`.
    pub(crate) fn conjunct_positions(&self, v: VertexId) -> Vec<Pos> {
        self.store
            .v(v)
            .conjuncts
            .iter()
            .filter_map(|c| match c.expr {
                // Go's Builtin.Source is nil. A reference to it has its own source.
                ConjExpr::Expr(e) if matches!(self.prog.ir(e), crate::ir::Ir::Builtin(_)) => None,
                ConjExpr::Expr(e) => Some(self.prog.pos(e)),
                ConjExpr::Value(_, pos) => (!pos.is_none()).then_some(pos),
            })
            .collect()
    }
}

/// Go's text for an invalid regular expression (`invalid regexp: error parsing regexp: ...`),
/// from the regex crate's message (pattern, caret line, `error: ...`).
fn regex_error(pattern: &str, rust: &str) -> String {
    let lines: Vec<&str> = rust.lines().collect();
    let what = lines.last().map_or(rust, |l| l.trim());
    let what = what.strip_prefix("error: ").unwrap_or(what);
    // The caret line marks the offending part of the pattern (indented like the pattern).
    let at = lines
        .iter()
        .position(|l| l.trim_start().starts_with('^'))
        .and_then(|i| {
            let indent = lines.get(i - 1)?.len() - lines.get(i - 1)?.trim_start().len();
            let start = lines[i].find('^')?.checked_sub(indent)?;
            let len = lines[i].matches('^').count();
            pattern.get(start..start + len)
        });
    let go = match what {
        "unopened group" => format!("unexpected ): `{pattern}`"),
        "unclosed group" => format!("missing closing ): `{pattern}`"),
        "unclosed character class" => {
            let from = pattern.rfind('[').unwrap_or(0);
            format!("missing closing ]: `{}`", &pattern[from..])
        }
        "repetition operator missing expression" => {
            format!(
                "missing argument to repetition operator: `{}`",
                at.unwrap_or(pattern)
            )
        }
        "invalid character class range" => {
            format!("invalid character class range: `{}`", at.unwrap_or(pattern))
        }
        _ if what.contains("escape") => {
            format!("invalid escape sequence: `{}`", at.unwrap_or(pattern))
        }
        _ => return format!("invalid regexp: {what}"),
    };
    format!("invalid regexp: error parsing regexp: {go}")
}

#[cfg(test)]
mod regex_error_tests {
    fn go_text(pattern: &str) -> String {
        let pattern = pattern.to_owned();
        let e = regex::Regex::new(&pattern)
            .err()
            .map_or_else(String::new, |e| e.to_string());
        super::regex_error(&pattern, &e)
    }

    #[test]
    fn go_messages() {
        assert_eq!(
            go_text("BAD)"),
            "invalid regexp: error parsing regexp: unexpected ): `BAD)`"
        );
        assert_eq!(
            go_text("a(b"),
            "invalid regexp: error parsing regexp: missing closing ): `a(b`"
        );
    }
}
