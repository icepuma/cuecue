//! The value store: arenas of vertices and environments addressed by `u32` ids.
//!
//! A [`Vertex`] is a node of the value graph (Go `adt.Vertex`): a field, list element, or
//! temporary value. It holds its declared conjuncts (expression + environment + closedness
//! context), and after evaluation its arcs, scalar state, closedness groups and status.
//! [`Env`]s are the runtime scopes a struct literal is evaluated in: `up` links the lexical
//! parent, `vertex` is the struct the literal was evaluated into, so a reference `up: n` finds its
//! struct by walking `n` environments up.

use std::sync::Arc;

use crate::error::Bottom;
use crate::hash::FxMap;
use crate::ir::{ArcType, ExprId, Pos};
use crate::kind::{DefaultMode, Kind};
use crate::label::Label;
use crate::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VertexId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct EnvId(pub u32);

/// A closedness group (see `closedness.rs`). `GroupId(0)` is "no group".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) struct GroupId(pub u32);

impl GroupId {
    pub(crate) const NONE: GroupId = GroupId(0);

    pub(crate) fn is_none(self) -> bool {
        self.0 == 0
    }
}

/// Where a conjunct came from (Go's `defID` with the `outerID` and `FromEmbed` it is
/// scheduled with): an entry of `Engine::defs`, whose chain of parents gives the positions of
/// the references, embeddings and struct scopes that led to it, for messages
/// (`posInfo.AncestorPositions`). Provenance only: it never tells conjuncts apart, so equality
/// and hashing ignore it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DefId {
    pub id: u32,
    /// Enclosing struct scope (Go's `outerID`), zero outside a scope.
    pub outer: u32,
    /// An embedding of a struct literal (Go's `FromEmbed`).
    pub embedding: u32,
    /// Go's typo-check `defID` of the conjunct, for statistics only (see `engine/stats.rs`).
    pub stat: u32,
}

impl PartialEq for DefId {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for DefId {}

impl std::hash::Hash for DefId {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

/// How a reference reaches a field in a definition (Go's crossesDefinition).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum RefScope {
    #[default]
    Local,
    /// A sibling reference resolved inside its own enclosing definition.
    Internal,
    Detached,
    External,
}

/// The closedness context a conjunct is evaluated in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) struct CloseCtx {
    pub scope: RefScope,
    /// Go's `FromDef`. A field admitted by a sibling embedding can have a
    /// closedness group without coming from that definition.
    pub from_def: bool,
    /// The group the conjunct's declarations belong to.
    pub group: GroupId,
    /// Inside a spread (`x...`): closedness of referenced values is dropped at every level.
    pub open: bool,
    /// The first reference followed to reach this conjunct (Go's oldest `CycleInfo.Refs`),
    /// inherited by child fields. Field order places structs reached through it there.
    pub via: Option<ExprId>,
    /// The kind of cycle the conjunct is in (Go's `CycleInfo.CycleType`), inherited by child
    /// fields.
    pub cycle: CycleType,
    /// The references followed to reach the conjunct, newest first (Go's `CycleInfo.Refs`),
    /// inherited by child fields.
    pub refs: RefId,
    /// Where the conjunct came from, for messages.
    pub def: DefId,
}

impl CloseCtx {
    /// Go's `CycleInfo.IsCyclic`.
    pub(crate) fn is_cyclic(&self) -> bool {
        self.cycle == CycleType::Cyclic
    }

    pub(crate) fn cycle_refs(&self) -> Option<RefId> {
        self.is_cyclic().then_some(self.refs)
    }

    /// Go's `setOptional`: an optional field, pattern constraint or disjunction term may go
    /// round a cycle once more.
    pub(crate) fn set_optional(&mut self) {
        if self.cycle == CycleType::No {
            self.cycle = CycleType::Optional;
        }
    }
}

/// Go's `CyclicType`: it may only increase for child conjuncts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) enum CycleType {
    #[default]
    No,
    /// An optional conjunct (`setOptional`): a cycle makes it `Maybe` instead of `Cyclic`.
    Optional,
    /// An optional conjunct that went round a cycle once.
    Maybe,
    /// A structural cycle.
    Cyclic,
}

/// A node of a reference chain (Go's `RefNode`) in [`crate::engine::Engine::refs`]; 0 ends
/// the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) struct RefId(pub u32);

/// A resolver already processed before a disjunction cloned its state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResolvedRef {
    pub id: RefId,
    pub open: bool,
    pub copied: bool,
}

/// Go's `RefNode`: reference `x` resolved to `arc` while evaluating `node`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RefNode {
    pub x: ExprId,
    pub arc: VertexId,
    pub node: VertexId,
    pub next: RefId,
    pub depth: u32,
}

/// A struct literal unified into a vertex (Go's `StructInfo`), for field order.
#[derive(Clone, Debug)]
pub(crate) struct StructRec {
    /// The `Ir::Struct` expression.
    pub lit: ExprId,
    pub sid: crate::ir::StructId,
    /// The comprehension firing that yielded it, or 0.
    pub comp: u32,
    /// How many more times it was unified in.
    pub repeats: u32,
    /// The environment of its declarations (the scope its `let`s are bound in), and those of
    /// each repeat.
    pub env: EnvId,
    pub repeat_envs: Vec<EnvId>,
    /// Added through a definition (Go's `StructInfo.fromDef`).
    pub from_def: bool,
}

/// What a conjunct holds.
#[derive(Clone, Debug)]
pub(crate) enum ConjExpr {
    Expr(ExprId),
    /// An already evaluated value (builtin results, comprehension variables, values from the
    /// host).
    Value(Value, Pos),
}

impl ConjExpr {
    /// A host value or builtin result without its own source node.
    pub(crate) fn value(v: Value) -> Self {
        Self::Value(v, Pos::NONE)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Conjunct {
    pub expr: ConjExpr,
    pub env: EnvId,
    pub close: CloseCtx,
}

/// Evaluation progress of a vertex.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Status {
    Unprocessed,
    /// Conjuncts are being processed; arcs found so far are visible.
    Expanding,
    /// All conjuncts processed: arcs, scalar state and disjunctions are known.
    Expanded,
    /// Children are being finalized.
    Finalizing,
    /// Fully evaluated, recursively.
    Final,
}

/// A runtime scope.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Env {
    pub up: Option<EnvId>,
    pub vertex: VertexId,
    /// For pattern constraints and dynamic fields: the label of the field being evaluated.
    pub label: Option<Label>,
}

/// One alternative of an evaluated disjunction.
#[derive(Clone, Debug)]
pub(crate) struct Disjunct {
    pub value: Value,
    pub mode: DefaultMode,
}

impl Disjunct {
    pub(crate) fn unique_default(ds: &[Self]) -> Option<&Value> {
        let mut defaults = ds.iter().filter(|d| d.mode == DefaultMode::Is);
        let first = defaults.next()?;
        defaults.next().is_none().then_some(&first.value)
    }
}

/// A recorded pattern constraint `[filter]: value`.
#[derive(Clone, Debug)]
pub(crate) struct Pattern {
    pub filter: ExprId,
    pub value: ExprId,
    pub env: EnvId,
    pub close: CloseCtx,
}

/// A list pattern `>=start: value`. Bare ellipses have no value expression.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListRest {
    pub start: u32,
    /// Number of field patterns already registered when this list was evaluated.
    pub preceding_patterns: usize,
    pub value: Option<ExprId>,
    pub env: EnvId,
    pub close: CloseCtx,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum PatternFilter<T = ExprId> {
    Field(T),
    List(u32),
}

/// Which labels a closedness group allows in one vertex.
#[derive(Clone, Debug, Default)]
pub(crate) struct Allowed {
    pub group: GroupId,
    pub labels: Vec<Label>,
    /// Indices into the vertex's patterns.
    pub patterns: Vec<u32>,
    pub open: bool,
}

/// See [`Extra::call_part`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallPart {
    Result,
    Args,
}

/// What last changed the kind of a vertex (Go's `nodeContext.kindExpr`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum KindExpr {
    /// Not tracked: messages describe the vertex by its value.
    #[default]
    None,
    /// The scalar of the vertex.
    Scalar,
    /// A type (`int`).
    Basic(Kind),
    /// A predeclared range (`int8`), by its expression in [`Program::ranges`].
    ///
    /// [`Program::ranges`]: crate::ir::Program::ranges
    Range(ExprId),
    /// [`Extra::kind_constraint`].
    Constraint,
    /// The struct or list literal ([`Extra::literal`]).
    Literal,
    /// A vertex unified in as a value without a literal (Go's `kindExpr` holding the
    /// `Vertex`, such as data a validator made), printed as its value.
    Vertex(VertexId),
    /// A conjunction or disjunction of list elements before unification.
    Terms(VertexId),
}

/// A let binding in field order. Repeated declarations share an arc but
/// resolve in the environment of each reference.
#[derive(Clone, Debug)]
pub(crate) struct LetArc {
    pub id: crate::ir::LetId,
    pub at: usize,
    pub env: Option<EnvId>,
    pub via: Vec<Option<ExprId>>,
}

/// A comparison that can change when a conditional adds fields.
#[derive(Clone, Debug)]
pub(crate) enum PostCheck {
    Comparison {
        env: EnvId,
        expr: ExprId,
        expect_error: bool,
        cycle_refs: Option<RefId>,
        chain: Vec<VertexId>,
    },
    /// A pending child was frozen by recursive validation. A later
    /// conjunct can rebuild its parent, so retain the path, not its ID.
    Frozen {
        path: Vec<Label>,
        error: Arc<Bottom>,
    },
}

/// Keep validation data separate so that scheduling a field, list or
/// disjunction alone does not allocate its constraint collections.
#[derive(Clone, Debug, Default)]
pub(crate) struct Validation {
    pub post_checks: Vec<PostCheck>,
    pub patterns: Vec<Pattern>,
    /// Repeated references under distinct recursively closed groups.
    pub aliases: Vec<(GroupId, GroupId)>,
    /// Constraints that are not yet satisfied by a concrete value (bounds, validators).
    pub constraints: Vec<(Value, Pos)>,
    pub list_rest: Vec<ListRest>,
    /// The fields closedness does not allow, with their errors: Go's `checkTypos` joins
    /// them into one error of the vertex (`AddChildError`, marked `CloseCheck`).
    pub close_errs: Vec<(VertexId, Arc<Bottom>)>,
    /// The bound or validator that is the [`Vertex::kind_expr`].
    pub kind_constraint: Option<Value>,
}

impl Validation {
    /// Go inserts list and field patterns into a single sequence. Keep
    /// field indices stable for closedness and merge the two on demand.
    pub(crate) fn ordered_patterns(
        &self,
    ) -> impl Iterator<Item = (PatternFilter, Option<ExprId>, EnvId, CloseCtx)> {
        let mut i = 0;
        let mut rest = self.list_rest.iter().peekable();
        std::iter::from_fn(move || {
            if let Some(r) = rest.next_if(|r| r.preceding_patterns == i) {
                return Some((PatternFilter::List(r.start), r.value, r.env, r.close));
            }
            let p = self.patterns.get(i)?;
            i += 1;
            Some((
                PatternFilter::Field(p.filter),
                Some(p.value),
                p.env,
                p.close,
            ))
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Comprehensions {
    /// The comprehension tasks of the vertex (Go's parent tasks of its arcs) queued, running
    /// or deferred: they may still add conjuncts. Track the body and fallback from when its struct
    /// literal schedules it until it completes, fails or is dropped (`Engine::comp_done`).
    pub active: Vec<(ExprId, Option<ExprId>)>,
    /// Comprehensions (by body) that last waited on another vertex still being evaluated,
    /// with the fields they declare: Go's pending arcs whose parent task is blocked.
    pub blocked: Vec<(ExprId, VertexId, Vec<Label>)>,
}

/// Additional state for expanded vertices.
#[derive(Clone, Debug, Default)]
pub(crate) struct Extra {
    /// A host expression with an independent, stable evaluation environment.
    pub host_root: bool,
    /// Value.Eval treats this vertex, but not its children, as data.
    pub evaluated_data: bool,
    pub checks: Option<Box<Validation>>,
    /// The product whose scalar read depends on this disjunction's default.
    pub default_attempt: Option<VertexId>,
    /// External wait inherited from a partial product.
    pub scalar_waits: Vec<VertexId>,
    /// A stalled reader already observed this node's type or bounds.
    pub scalar_frozen: bool,
    /// The first failed read after the scheduler froze an unresolved scalar.
    pub frozen_cycle: Option<Arc<Bottom>>,
    /// For a vertex evaluating an inline expression (`(f & {n: 1}).out`): that expression.
    pub temp_of: Option<ExprId>,
    /// Original vertex shared by a close wrapper (Go's OpContext.Wrap).
    pub wrapped: Option<VertexId>,
    /// Completed vertex expressions inherited by the disjunction's overlays.
    /// Keep the kind known at insertion, before pending list elements run.
    pub completed: Vec<(ExprId, EnvId, VertexId, Kind)>,
    /// The inline expression reached an ancestor during expansion. A later
    /// selection can still encounter this cycle after its tasks have finished.
    pub inline_ancestor_cycle: bool,
    /// `CompleteArcsShallow` leaves the cycle check for subfield processing.
    pub pending_structural_cycle: bool,
    /// A loop finalized the field set, which published the scheduler's
    /// error as the base value before recursive finalization.
    pub field_set_failed: bool,
    /// Errors of tasks waiting for shallow or recursive completion.
    pub pending_error: Option<Arc<Bottom>>,
    /// No alternative survived. The disjunction already owns the field errors.
    pub empty_disjunction: bool,
    /// The part of a function call this vertex is (Go's `atCallSite`): errors at or under
    /// the result take the path of the call site followed by their path within the
    /// result; errors at or under the arguments take the path of the call site.
    pub call_part: Option<CallPart>,
    /// Base kind published by evalArcTypes before a pending field's resolvers ran.
    pub arc_base: Option<Kind>,
    /// Internal scalars whose remaining constraints this reader must check.
    pub deferred_reads: Vec<VertexId>,
    /// Readers that finished a first pass before this arc's parent finished
    /// declaring fields. Their scheduler tracks the next conjunct to copy.
    pub receivers: Vec<VertexId>,
    /// Number of conjuncts already scheduled and the state to resume on the next addition.
    pub scheduled: Option<(usize, Box<crate::engine::NodeCtx>)>,
    /// Work deferred after a reader obtained the field set or a concrete scalar.
    pub deferred_tasks: Option<Box<crate::engine::NodeCtx>>,
    comps: Option<Box<Comprehensions>>,
    /// The vertex's error when it is only that of comprehensions still blocked when it was
    /// expanded (Go keeps their tasks, and the error in `nodeContext.errs`, until the node is
    /// finalized): a lookup before then reads the fields so far.
    pub blocked_err: Option<std::sync::Arc<crate::error::Bottom>>,
    /// The cycle came from a task that failed without yielding. Go's
    /// temporary cycle placeholder is the only cycle a branch can ignore.
    pub failed_cycle: bool,
    pub allowed: Vec<Allowed>,
    pub disjuncts: Vec<Disjunct>,
    /// For disjunct vertices: the term chosen for each disjunction.
    pub choices: Vec<(DisjKey, u32)>,
    /// References resolved before a shared target started forwarding.
    pub shared_refs: Vec<ResolvedRef>,
    /// For disjunct vertices: disjunctions of the vertex not chosen yet, left out (later
    /// steps of the cross product).
    pub deferred: Vec<DisjKey>,
    /// For disjunct vertices: the default mode of the cross product so far (Go's
    /// `defaultMode` handed to a disjunct).
    pub left_mode: crate::kind::DefaultMode,
    /// For disjunct vertices entered with no default mode: the mode their own disjunctions
    /// gave them on coming down to one result (Go sets the disjunct node's `defaultMode`).
    pub own_mode: Option<crate::kind::DefaultMode>,
    /// An operand reference not reached through a cycle read the vertex while it was not yet
    /// evaluated (Go's `processRef` setting `hasNonCycle`): a lookup counts as new structure.
    pub looked_up: bool,
    /// Closedness was checked (Go's `checkTypos` runs once a node is complete).
    pub typos_checked: bool,
    /// For disjunct vertices: evaluated only in part (Go's `attemptOnly` run mode), as a
    /// step before the last of the cross product. Disjunctions within it do not finalize.
    pub attempt_only: bool,
    /// Corresponding vertex of the previous partial cross product.
    pub previous: Option<VertexId>,
    /// The kinds of the conjuncts conflict (Go's `nodeContext.kind == BottomKind`).
    pub kind_conflict: bool,
    /// Struct literals unified in, in order.
    pub structs: Vec<StructRec>,
    pub let_arcs: Vec<LetArc>,
    /// The length of a closed list.
    pub list_len: Option<u32>,
    /// Where a computed list (a builtin result) set `list_len`: Go reports length conflicts
    /// there.
    pub list_len_computed: Option<crate::ir::Pos>,
    /// Longest list contribution, including open data.
    pub max_list_len: u32,
    /// The first struct or list literal unified in (how Go names the value
    /// in messages), or a scalar's original literal for export.
    pub literal: Option<ExprId>,
    /// Where the positions of the scalar start in `Vertex::pos`: those before are of the
    /// types noted earlier, which are no part of the scalar (Go's `n.scalar`).
    pub scalar_from: u32,
    /// For the vertex of a `let`: its label in error paths (Go's let arc label).
    pub let_label: Option<Label>,
    /// Go's `AddChildError` (a `ChildError` `BaseValue`): the first fatal error of a field
    /// that `faultsParent`, with the vertex it arose in. Set when the vertex is finalized.
    pub child_err: Option<(VertexId, Arc<Bottom>)>,
}

/// Identifies a disjunction within a vertex's conjuncts, so disjunct vertices can pick one of
/// its terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DisjKey {
    /// The `n`-th disjunction of an expression met while evaluating a vertex. Environments
    /// are not part of the key: those of the vertex itself (and comprehension bindings) are
    /// recreated in each disjunct, while conjuncts are processed in the same order.
    Expr(ExprId, u32),
    Value(VertexId),
}

/// A node of the value graph.
#[derive(Clone, Debug)]
pub(crate) struct Vertex {
    pub label: Label,
    pub parent: Option<VertexId>,
    /// This vertex or an ancestor evaluates an inline expression ([`Extra::temp_of`]). Kept
    /// by [`Store::new_vertex`], [`Store::set_parent`] and [`Store::mark_temp`], so the engine
    /// does not walk to the root for it on every expansion.
    pub in_temp: bool,
    /// A comprehension binding has no path. Its consumer checks validators.
    pub dynamic_binding: bool,
    pub arc_type: ArcType,
    pub status: Status,
    /// All arcs exist although the vertex is still being evaluated (patterns pending).
    pub fields_known: bool,
    pub conjuncts: Vec<Conjunct>,
    pub arcs: Vec<VertexId>,
    /// Basic kinds still possible.
    pub kind: Kind,
    /// The concrete scalar, if any.
    pub scalar: Option<Value>,
    /// Where the scalar came from (Go's `Pos` of the scalar value).
    pub scalar_pos: Pos,
    /// The error, if the vertex evaluated to bottom.
    pub err: Option<Arc<Bottom>>,
    /// Set when the vertex was replaced by another (structure sharing, single disjunct).
    pub forward: Option<VertexId>,
    /// `forward` is structure sharing (see `share.rs`).
    pub shared: bool,
    /// Shared only through opened references (Go's `OpenedShared`).
    pub opened_shared: bool,
    /// Shared through a reference naming a definition (Go's `ClosedShared`).
    pub closed_shared: bool,
    /// The vertex is an evaluated disjunction with several remaining disjuncts.
    pub is_disjunction: bool,
    /// List: the vertex had a list literal; `closed_len` is the length when no `...` was seen.
    pub is_list: bool,
    pub list_open: bool,
    /// The vertex had a struct literal.
    pub is_struct: bool,
    /// The vertex is a disjunct being evaluated (not a field of the tree).
    pub is_disjunct: bool,
    /// Recursive closedness known at this point in evaluation (Go `ClosedRecursive`).
    pub closed_recursive: bool,
    /// What last changed the kind (Go's `nodeContext.kindExpr`), which kind conflicts name.
    pub kind_expr: KindExpr,
    /// Where [`Vertex::kind_expr`] is written.
    pub kind_pos: Pos,
    /// Positions of the conjuncts that determined the value, for messages.
    pub pos: Vec<Pos>,
    /// Where the conjuncts that last set the kind and the scalar came from (Go's `kindID`,
    /// `scalarID`), for messages.
    pub kind_def: u32,
    pub scalar_def: u32,
    pub extra: Option<Box<Extra>>,
}

impl Vertex {
    pub(crate) fn evaluated_data(&self) -> bool {
        self.extra.as_ref().is_some_and(|e| e.evaluated_data)
    }

    pub(crate) fn new(label: Label, parent: Option<VertexId>) -> Vertex {
        Vertex {
            label,
            parent,
            arc_type: ArcType::NotPresent,
            status: Status::Unprocessed,
            fields_known: false,
            conjuncts: Vec::new(),
            arcs: Vec::new(),
            kind: Kind::TOP,
            scalar: None,
            scalar_pos: Pos::NONE,
            err: None,
            forward: None,
            shared: false,
            opened_shared: false,
            closed_shared: false,
            is_disjunction: false,
            is_list: false,
            list_open: false,
            is_struct: false,
            is_disjunct: false,
            closed_recursive: label.is_def(),
            kind_expr: KindExpr::None,
            kind_pos: Pos::NONE,
            pos: Vec::new(),
            kind_def: 0,
            scalar_def: 0,
            extra: None,
            in_temp: false,
            dynamic_binding: false,
        }
    }

    pub(crate) fn extra(&mut self) -> &mut Extra {
        self.extra.get_or_insert_with(Box::default)
    }

    pub(crate) fn comps(&self) -> Option<&Comprehensions> {
        self.extra.as_ref()?.comps.as_deref()
    }

    pub(crate) fn comps_mut(&mut self) -> &mut Comprehensions {
        self.extra().comps.get_or_insert_default()
    }

    pub(crate) fn checks(&self) -> Option<&Validation> {
        self.extra.as_ref()?.checks.as_deref()
    }

    pub(crate) fn checks_mut(&mut self) -> &mut Validation {
        self.extra().checks.get_or_insert_default()
    }

    pub(crate) fn failed_cycle(&self) -> bool {
        self.extra.as_ref().is_some_and(|e| e.failed_cycle)
    }

    /// A selected alternative is a value. Lets and function frames also
    /// hide their path via `is_disjunct`, but have no disjunction choices.
    pub(crate) fn has_choices(&self) -> bool {
        self.is_disjunct && self.extra.as_ref().is_some_and(|e| !e.choices.is_empty())
    }

    pub(crate) fn selected_disjunct(&self) -> bool {
        self.conjuncts.is_empty() && self.has_choices()
    }

    pub(crate) fn has_deferred_tasks(&self) -> bool {
        self.extra
            .as_ref()
            .is_some_and(|e| e.deferred_tasks.is_some())
    }

    pub(crate) fn deferred_reads(&self) -> &[VertexId] {
        self.extra.as_ref().map_or(&[], |e| &e.deferred_reads)
    }

    pub(crate) fn let_arcs(&self) -> &[LetArc] {
        self.extra.as_ref().map_or(&[], |e| &e.let_arcs)
    }

    pub(crate) fn patterns(&self) -> &[Pattern] {
        self.checks().map_or(&[], |e| &e.patterns)
    }

    /// Go's nodeContext.disjuncts: nested cross products still use evaluation order.
    pub(crate) fn disjuncts(&self) -> &[Disjunct] {
        self.extra.as_ref().map_or(&[], |e| &e.disjuncts)
    }

    /// Go's finalizeDisjunctions builds Disjunction.Values separately. Each
    /// default swaps with the first non-default, moving that value to its slot.
    pub(crate) fn disjunction_values(&self) -> Vec<Disjunct> {
        let mut values = self.disjuncts().to_vec();
        let mut next = 0;
        for i in 0..values.len() {
            if values[i].mode == DefaultMode::Is {
                values.swap(i, next);
                next += 1;
            }
        }
        values
    }

    pub(crate) fn constraints(&self) -> &[(Value, Pos)] {
        self.checks().map_or(&[], |e| &e.constraints)
    }

    pub(crate) fn allowed(&self) -> &[Allowed] {
        self.extra.as_ref().map_or(&[], |e| &e.allowed)
    }
}

/// Arenas of one evaluation.
#[derive(Clone, Debug, Default)]
pub(crate) struct Store {
    pub(crate) vertices: Vec<Vertex>,
    /// Go's zero Value, shared by absent operands such as the bounds of a[:].
    pub(crate) zero: Option<VertexId>,
    pub(crate) envs: Vec<Env>,
    /// Index from (parent, label) to arc for vertices with many arcs.
    pub(crate) arc_index: FxMap<(VertexId, Label), VertexId>,
}

/// Arc count above which lookups go through `arc_index`.
const INDEX_THRESHOLD: usize = 8;

impl Store {
    /// Reserved storage of the two contiguous evaluation arenas. Values
    /// allocated separately by a vertex are outside these buffers.
    pub(crate) fn arena_bytes(&self) -> usize {
        self.vertices
            .capacity()
            .saturating_mul(size_of::<Vertex>())
            .saturating_add(self.envs.capacity().saturating_mul(size_of::<Env>()))
    }

    pub(crate) fn zero_value(&mut self) -> VertexId {
        if let Some(id) = self.zero {
            return id;
        }
        let mut v = Vertex::new(Label::index(0), None);
        v.kind = Kind::BOTTOM;
        v.status = Status::Final;
        let id = self.push_vertex(v);
        self.zero = Some(id);
        id
    }

    pub(crate) fn new_vertex(&mut self, label: Label, parent: Option<VertexId>) -> VertexId {
        let mut x = Vertex::new(label, parent);
        x.closed_recursive |= parent.is_some_and(|p| self.v(p).closed_recursive);
        x.in_temp = parent.is_some_and(|p| self.v(p).in_temp);
        self.push_vertex(x)
    }

    pub(crate) fn push_vertex(&mut self, x: Vertex) -> VertexId {
        let id = VertexId(u32::try_from(self.vertices.len()).unwrap_or(u32::MAX));
        self.vertices.push(x);
        self.index_arcs(id);
        id
    }

    /// The index belongs to the parent ID, even when a shallow copy
    /// shares all its members with the original vertex.
    pub(crate) fn index_arcs(&mut self, v: VertexId) {
        let arcs = &self.vertices[v.0 as usize].arcs;
        if arcs.len() > INDEX_THRESHOLD {
            for &a in arcs {
                let label = self.v(a).label;
                self.arc_index.insert((v, label), a);
            }
        }
    }

    /// Makes `v` the vertex evaluating the inline expression `e`.
    pub(crate) fn mark_temp(&mut self, v: VertexId, e: ExprId) {
        let x = self.vm(v);
        x.extra().temp_of = Some(e);
        x.in_temp = true;
    }

    /// Moves `v` under `parent`, updating [`Vertex::in_temp`] below it.
    pub(crate) fn set_parent(&mut self, v: VertexId, parent: Option<VertexId>) {
        self.vm(v).parent = parent;
        let mut stack = vec![v];
        while let Some(w) = stack.pop() {
            let x = self.v(w);
            let in_temp = x.extra.as_ref().is_some_and(|e| e.temp_of.is_some())
                || x.parent.is_some_and(|p| self.v(p).in_temp);
            if in_temp != x.in_temp || w == v {
                stack.extend(x.arcs.iter().copied());
                self.vm(w).in_temp = in_temp;
            }
        }
    }

    pub(crate) fn new_env(&mut self, env: Env) -> EnvId {
        let id = EnvId(u32::try_from(self.envs.len()).unwrap_or(u32::MAX));
        self.envs.push(env);
        id
    }

    pub(crate) fn v(&self, id: VertexId) -> &Vertex {
        &self.vertices[id.0 as usize]
    }

    pub(crate) fn vm(&mut self, id: VertexId) -> &mut Vertex {
        &mut self.vertices[id.0 as usize]
    }

    pub(crate) fn env(&self, id: EnvId) -> &Env {
        &self.envs[id.0 as usize]
    }

    /// Follows forwarding to the vertex that holds the value.
    pub(crate) fn deref(&self, mut id: VertexId) -> VertexId {
        while let Some(f) = self.v(id).forward {
            id = f;
        }
        id
    }

    /// Go's `DerefNonDisjunct` keeps the reference that selected a disjunct.
    pub(crate) fn deref_non_disjunct(&self, mut id: VertexId) -> VertexId {
        while let Some(f) = self.v(id).forward
            && !self.v(f).has_choices()
        {
            id = f;
        }
        id
    }

    /// [`Store::deref`] up to a vertex that shares another (Go's `DerefNonShared`).
    pub(crate) fn deref_unshared(&self, mut id: VertexId) -> VertexId {
        while !self.v(id).shared
            && let Some(f) = self.v(id).forward
        {
            id = f;
        }
        id
    }

    /// The arc of `v` with `label`, without evaluating anything.
    pub(crate) fn arc(&self, v: VertexId, label: Label) -> Option<VertexId> {
        let vx = self.v(v);
        if vx.arcs.len() > INDEX_THRESHOLD {
            return self.arc_index.get(&(v, label)).copied();
        }
        vx.arcs.iter().copied().find(|&a| self.v(a).label == label)
    }

    /// Adds a new arc to `v`.
    pub(crate) fn push_arc(&mut self, v: VertexId, label: Label) -> VertexId {
        let a = self.new_vertex(label, Some(v));
        self.vm(a).closed_recursive |= self.v(v).closed_recursive;
        let n = self.v(v).arcs.len();
        self.vm(v).arcs.push(a);
        if n == INDEX_THRESHOLD {
            self.index_arcs(v);
        } else if n > INDEX_THRESHOLD {
            self.arc_index.insert((v, label), a);
        }
        a
    }
}
