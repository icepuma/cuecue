//! Expansion: processing the conjuncts of a vertex (unification).

use std::sync::Arc;

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode, combine};
use crate::ir::{BoundOp, Comprehension, ExprId, Ir, Pos, StructId};
use crate::kind::Kind;
use crate::store::{CloseCtx, ConjExpr, Conjunct, DisjKey, EnvId, GroupId, Status, VertexId};
use crate::value::Value;

/// A disjunction found while expanding.
#[derive(Clone, Debug)]
pub(crate) struct Disj {
    pub(crate) key: DisjKey,
    pub(crate) terms: Vec<(Conjunct, bool)>,
    pub(crate) has_defaults: bool,
}

/// Work that could not be done yet.
#[derive(Clone, Debug)]
pub(crate) enum Pending {
    Conj(Conjunct),
    Dynamic {
        sid: StructId,
        idx: usize,
        env: EnvId,
        close: CloseCtx,
    },
    Comp {
        comp: Box<Comprehension>,
        env: EnvId,
        close: CloseCtx,
    },
}

/// Per-expansion state.
#[derive(Debug)]
pub(crate) struct NodeCtx {
    pub(crate) v: VertexId,
    pub(crate) pending: Vec<(Pending, Arc<Bottom>)>,
    pub(crate) comps: Vec<Pending>,
    pub(crate) disjunctions: Vec<Disj>,
    /// Pre-v0.18 struct literals embedding a definition: (literal, first group index, env).
    pub(crate) legacy: Vec<(crate::ir::StructId, usize, EnvId)>,
    /// Vertices already unified in, with the closedness context. The same vertex spread
    /// (`#Base...`) under a new context is unified again so its declarations land in that
    /// group too, but only a few times: recursive definitions nest new groups forever.
    /// Re-unifying closed references too is exponential on shared task graphs.
    // ponytail: the cap is a heuristic; compare group chains if a case needs more depth.
    seen: Vec<(VertexId, CloseCtx)>,
    /// `(new, old)`: a vertex seen again under group `new` was unified only under `old`; what
    /// `old` allows is copied to `new` once the node settles.
    aliases: Vec<(GroupId, GroupId)>,
    pub(crate) progress: u64,
    /// The comprehension firing being yielded (Go's `CompID`), or 0.
    pub(crate) comp: u32,
    /// The expression whose value is being added, to key value disjunctions stably.
    origin: Option<ExprId>,
    /// How often each disjunction expression was met (for [`DisjKey::Expr`]).
    occurrences: Vec<(ExprId, u32)>,
    /// A reference was followed to a vertex an ancestor also followed.
    cyclic: bool,
    /// Some conjunct did not come through such a cyclic reference.
    noncyclic: bool,
    /// Own fields (or fields below them) embedded here (`t: {c, c: c: g: 1}`) with how many of their conjuncts were
    /// unified; what the embedding adds to them is embedded too (`reembed`).
    pub(crate) embeds: Vec<(Vec<crate::label::Label>, usize, CloseCtx)>,
    /// A `_` (or a validator of any kind) was unified in (Go's `nodeContext.hasTop`).
    has_top: bool,
    /// A reference to an ancestor was met (Go's `hasAncestorCycle`).
    ancestor_cycle: bool,
    /// A conjunct not reached through a cycle gave the vertex a value of its own (Go's
    /// `hasNonCycle`): references to ancestors are then unified rather than a structural
    /// cycle (`a: b: {v: a.b & 1}` is a conflict).
    has_non_cycle: bool,
    /// References to ancestors parked until such a conjunct shows up (Go's
    /// `cyclicConjuncts`).
    cyclic_conjuncts: Vec<(VertexId, CloseCtx, Pos)>,
}

impl NodeCtx {
    /// Go's `updateCyclicStatus` / `overrideCyclicConjuncts`: a conjunct not reached through
    /// a cycle that gives the vertex a value lets the parked references to ancestors in: they
    /// are scheduled, so [`Engine::settle`] adds them.
    fn update_cyclic_status(&mut self, close: CloseCtx) {
        if close.cyclic || self.has_non_cycle {
            return;
        }
        self.has_non_cycle = true;
    }
}

impl Engine {
    /// Processes all conjuncts of `v` (see module docs of `engine`).
    pub(crate) fn expand(&mut self, v: VertexId) {
        crate::engine::grow_stack(|| self.expand_inner(v));
    }

    fn expand_inner(&mut self, v: VertexId) {
        let v = self.store.deref(v);
        let x = self.store.v(v);
        // A vertex that failed only because a vertex it refers to was still being evaluated
        // (`x: y + 100, y: x - 100, x: 200`) is evaluated again once that one may be done.
        if x.status >= Status::Expanded
            && x.status != Status::Finalizing
            && x.err.as_ref().is_some_and(|e| e.code == ErrCode::Cycle)
            && !x.is_disjunct
        {
            let n = self.cycle_retries.entry(v).or_insert(0);
            if *n < 8 {
                *n += 1;
                self.reset(v);
            }
        }
        if self.store.v(v).status != Status::Unprocessed {
            return;
        }
        if let Some(p) = &mut self.probe {
            p.expanded.push(v);
        }
        if let Err(b) = self.enter() {
            let vx = self.store.vm(v);
            vx.err = Some(b);
            vx.status = Status::Final;
            return;
        }
        self.store.vm(v).status = Status::Expanding;
        let mut ctx = NodeCtx {
            v,
            pending: Vec::new(),
            comps: Vec::new(),
            disjunctions: Vec::new(),
            seen: Vec::new(),
            aliases: Vec::new(),
            legacy: Vec::new(),
            comp: 0,
            progress: 0,
            origin: None,
            occurrences: Vec::new(),
            cyclic: false,
            noncyclic: false,
            embeds: Vec::new(),
            has_top: false,
            ancestor_cycle: false,
            has_non_cycle: false,
            cyclic_conjuncts: Vec::new(),
        };
        let conjuncts = self.store.v(v).conjuncts.clone();
        for c in conjuncts {
            self.add_conjunct(&mut ctx, c);
        }
        self.settle(&mut ctx);
        self.reembed(&mut ctx);
        self.mark_embedding_struct(&ctx);
        // Go's `assertStructuralCycle` / `hasOnlyCyclicConjuncts`.
        ctx.cyclic_conjuncts.clear();
        if (ctx.ancestor_cycle && !ctx.has_non_cycle) || (ctx.cyclic && !ctx.noncyclic) {
            let b = Bottom::new(ErrCode::StructuralCycle, "structural cycle");
            self.add_err(v, b.arc());
        }
        for (sid, from, env) in std::mem::take(&mut ctx.legacy) {
            self.allow_own_fields(v, sid, from, env);
        }
        if ctx.disjunctions.is_empty() && ctx.pending.is_empty() {
            self.store.vm(v).extra().fields_known = true;
        }
        self.apply_patterns(v);
        self.apply_list_rest(v);
        for (new, old) in std::mem::take(&mut ctx.aliases) {
            self.copy_allowed(v, new, old);
        }
        // With disjunctions, the terms may declare the fields (`#O: {{a: int} | {b: int}, ...}`):
        // every disjunct checks closedness with its terms in.
        if ctx.disjunctions.is_empty() {
            self.check_closedness(v);
        }
        self.check_list_len(v);
        if !ctx.disjunctions.is_empty() && self.store.v(v).err.is_none() {
            self.process_disjunctions(&mut ctx);
        }
        let vx = self.store.vm(v);
        if vx.status == Status::Expanding {
            vx.status = Status::Expanded;
        }
        self.leave();
    }

    /// Go's `validateValue`: a struct literal whose embeddings and comprehensions yielded no
    /// value (`{if false {1}}`) makes the vertex a struct, unless something top-like was
    /// unified in or the vertex is still waiting on work.
    fn mark_embedding_struct(&mut self, ctx: &NodeCtx) {
        let x = self.store.v(ctx.v);
        let structs = x.extra.as_ref().is_some_and(|e| !e.structs.is_empty());
        if structs
            && !ctx.has_top
            && ctx.pending.is_empty()
            && ctx.disjunctions.is_empty()
            && x.err.is_none()
            && x.scalar.is_none()
            && !(x.is_struct || x.is_list || x.is_disjunction)
            && x.kind.overlaps(Kind::STRUCT)
        {
            self.mark_struct(ctx.v, Pos::NONE, None);
        }
    }

    /// Retries pending work and runs comprehensions until nothing changes.
    pub(crate) fn settle(&mut self, ctx: &mut NodeCtx) {
        // A fixpoint: each round either makes progress or ends the loop.
        loop {
            let before = ctx.progress;
            if ctx.has_non_cycle {
                for (w, close, pos) in std::mem::take(&mut ctx.cyclic_conjuncts) {
                    self.add_vertex(ctx, w, close, pos);
                }
            }
            let pending = std::mem::take(&mut ctx.pending);
            for (p, _) in pending {
                self.run_pending(ctx, p);
            }
            let comps = std::mem::take(&mut ctx.comps);
            self.run_comps(ctx, comps);
            let parked = ctx.has_non_cycle && !ctx.cyclic_conjuncts.is_empty();
            if ctx.pending.is_empty() && ctx.comps.is_empty() && !parked {
                return;
            }
            if ctx.progress == before {
                break;
            }
        }
        // Every disjunct evaluates the conjuncts again, with its term: a comprehension that is
        // incomplete here may run there (`if type == "bar"` beside
        // `{type: "foo"} | {type: "bar"}`).
        if !ctx.disjunctions.is_empty() {
            ctx.pending
                .retain(|(p, _)| !matches!(p, Pending::Comp { .. }));
        }
        for (_, b) in std::mem::take(&mut ctx.pending) {
            // A reference cycle through a vertex that has a concrete value from another
            // conjunct is resolved by that value (`z3: z1 - 3, z3: 8`).
            let x = self.store.v(ctx.v);
            if b.code == ErrCode::Cycle
                && x.err.is_none()
                && x.scalar.as_ref().is_some_and(Value::is_concrete_scalar)
            {
                continue;
            }
            self.add_err(ctx.v, b);
        }
    }

    pub(crate) fn run_pending(&mut self, ctx: &mut NodeCtx, p: Pending) {
        match p {
            Pending::Conj(c) => self.add_conjunct(ctx, c),
            Pending::Dynamic {
                sid,
                idx,
                env,
                close,
            } => self.add_dynamic(ctx, sid, idx, env, close),
            Pending::Comp { comp, env, close } => self.run_comprehension(ctx, &comp, env, close),
        }
    }

    pub(crate) fn defer(&mut self, ctx: &mut NodeCtx, p: Pending, b: Arc<Bottom>) {
        if b.is_incomplete() {
            ctx.pending.push((p, b));
        } else {
            self.add_err(ctx.v, b);
        }
    }

    pub(crate) fn add_err(&mut self, v: VertexId, b: Arc<Bottom>) {
        let vx = self.store.vm(v);
        vx.err = Some(match vx.err.take() {
            Some(e) => combine(e, b),
            None => b,
        });
    }

    pub(crate) fn add_conjunct(&mut self, ctx: &mut NodeCtx, c: Conjunct) {
        if let Err(b) = self.step() {
            self.add_err(ctx.v, b);
            return;
        }
        match c.expr {
            ConjExpr::Value(val) => self.add_value(ctx, val, c.close, Pos::NONE),
            ConjExpr::Expr(e) => self.add_expr(ctx, e, c.env, c.close),
        }
    }

    pub(crate) fn add_expr(&mut self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        let pos = self.prog.pos(e);
        if !matches!(
            self.prog.ir(e),
            Ir::FieldRef { .. }
                | Ir::LetRef { .. }
                | Ir::Selector { .. }
                | Ir::Index { .. }
                | Ir::Import(_)
                | Ir::Unify(..)
                | Ir::Disjunction { .. }
                | Ir::Call { .. }
        ) {
            ctx.noncyclic = true;
        }
        match self.prog.ir(e) {
            Ir::Top => {
                ctx.progress += 1;
                ctx.has_top = true;
                ctx.update_cyclic_status(close);
            }
            Ir::Struct(sid) => {
                let sid = *sid;
                ctx.update_cyclic_status(close);
                self.add_struct(ctx, sid, e, env, close, pos);
            }
            Ir::List { .. } => {
                ctx.update_cyclic_status(close);
                self.add_list(ctx, e, env, close);
            }
            Ir::Unify(x, y) => {
                let (x, y) = (*x, *y);
                self.add_expr(ctx, x, env, close);
                self.add_expr(ctx, y, env, close);
            }
            Ir::Disjunction {
                elems,
                has_defaults,
            } => {
                let key = Self::disj_key(ctx, e);
                if let Some(i) = self.choice(ctx.v, key) {
                    if let Some(&(x, _)) = elems.get(i) {
                        self.add_expr(ctx, x, env, close);
                    }
                    return;
                }
                if self.deferred(ctx.v, key) {
                    return;
                }
                let terms = elems
                    .iter()
                    .map(|&(x, m)| {
                        (
                            Conjunct {
                                expr: ConjExpr::Expr(x),
                                env,
                                close,
                            },
                            m,
                        )
                    })
                    .collect();
                ctx.disjunctions.push(Disj {
                    key,
                    terms,
                    has_defaults: *has_defaults,
                });
            }
            Ir::Open(x) => {
                let x = *x;
                let close = CloseCtx {
                    open: true,
                    ..close
                };
                self.add_expr(ctx, x, env, close);
            }
            Ir::FieldRef { .. }
            | Ir::Selector { .. }
            | Ir::Index { .. }
            | Ir::LetRef { .. }
            | Ir::ValueRef { .. }
            | Ir::SelfRef
            | Ir::Import(_) => match self.resolve(e, env) {
                Ok(Some(w)) => {
                    let close = CloseCtx {
                        via: close.via.or(Some(e)),
                        ..close
                    };
                    self.add_vertex(ctx, w, close, pos);
                }
                Ok(None) => {
                    let val = self.eval_expr(e, env);
                    self.add_value_or_defer(ctx, val, e, env, close, pos);
                }
                Err(b) => {
                    let p = Pending::Conj(Conjunct {
                        expr: ConjExpr::Expr(e),
                        env,
                        close,
                    });
                    self.defer(ctx, p, b);
                }
            },
            _ => {
                let val = self.eval_expr(e, env);
                self.add_value_or_defer(ctx, val, e, env, close, pos);
            }
        }
    }

    fn add_value_or_defer(
        &mut self,
        ctx: &mut NodeCtx,
        val: Value,
        e: ExprId,
        env: EnvId,
        close: CloseCtx,
        pos: Pos,
    ) {
        if let Value::Bottom(b) = &val
            && b.is_incomplete()
        {
            let p = Pending::Conj(Conjunct {
                expr: ConjExpr::Expr(e),
                env,
                close,
            });
            let b = b.clone();
            self.defer(ctx, p, b);
            return;
        }
        ctx.origin = Some(e);
        self.add_value(ctx, val, close, pos);
        ctx.origin = None;
    }

    fn disj_key(ctx: &mut NodeCtx, e: ExprId) -> DisjKey {
        let n = if let Some(o) = ctx.occurrences.iter_mut().find(|(x, _)| *x == e) {
            o.1 += 1;
            o.1
        } else {
            ctx.occurrences.push((e, 0));
            0
        };
        DisjKey::Expr(e, n)
    }

    /// Whether the disjunction `key` is left to a later step of `v`'s cross product.
    fn deferred(&self, v: VertexId, key: DisjKey) -> bool {
        self.store
            .v(v)
            .extra
            .as_ref()
            .is_some_and(|e| e.deferred.contains(&key))
    }

    /// The disjunct chosen for `key` in `v` or one of its disjunct ancestors.
    fn choice(&self, v: VertexId, key: DisjKey) -> Option<usize> {
        let x = self.store.v(v);
        x.extra
            .as_ref()
            .and_then(|e| e.choices.iter().find(|(k, _)| *k == key))
            .map(|&(_, i)| i as usize)
    }

    /// Whether an ancestor of `v` (not counting the vertex `v` is a disjunct of) already
    /// unified `w` through a reference.
    // ponytail: walks the ancestor chain per reference, O(depth); keep a persistent set per
    // vertex if deep trees make this hot.
    fn followed_above(&self, v: VertexId, w: VertexId) -> bool {
        let mut a = v;
        while self.store.v(a).is_disjunct {
            match self.store.v(a).parent {
                Some(p) => a = p,
                None => return false,
            }
        }
        let mut cur = self.store.v(a).parent;
        while let Some(c) = cur {
            let x = self.store.v(c);
            if x.extra.as_ref().is_some_and(|e| e.followed.contains(&w)) {
                return true;
            }
            cur = x.parent;
        }
        false
    }

    /// Whether an inline value (`({_i: w, o: _i.app}).o`) lies between ancestor `a` and `v`:
    /// it is evaluated only as far as it is selected, so it does not repeat `a` structurally.
    fn inline_between(&self, a: VertexId, v: VertexId) -> bool {
        let mut cur = Some(v);
        while let Some(c) = cur
            && c != a
        {
            let x = self.store.v(c);
            if x.extra.as_ref().is_some_and(|e| e.temp_of.is_some()) {
                return true;
            }
            cur = x.parent;
        }
        false
    }

    /// Whether `a` is `v` or one of its ancestors.
    fn is_ancestor(&self, a: VertexId, v: VertexId) -> bool {
        let mut cur = Some(v);
        let mut n = 0;
        while let Some(c) = cur {
            if c == a {
                return true;
            }
            cur = self.store.v(c).parent;
            n += 1;
            if n > 100_000 {
                return false;
            }
        }
        false
    }

    /// Whether a reference to `w` carries the closedness `w` inherited from an enclosing
    /// definition. Go keeps it only where `w` is part of a definition, directly or through
    /// structure sharing (`a: #A` makes `a.b` the definition's `b`); selecting into a value
    /// that only unifies a definition with more (`p: #P, p: {...}`) gives an open value.
    pub(crate) fn keeps_closedness(&self, w: VertexId) -> bool {
        let mut cur = Some(w);
        while let Some(u) = cur {
            let x = self.store.v(u);
            if x.label.is_def() {
                return true;
            }
            if let [c] = x.conjuncts.as_slice()
                && let ConjExpr::Expr(e) = c.expr
                && matches!(
                    self.prog.ir(e),
                    Ir::FieldRef { .. }
                        | Ir::Selector { .. }
                        | Ir::Index { .. }
                        | Ir::ValueRef { .. }
                        | Ir::Import(_)
                )
            {
                return true;
            }
            cur = x.parent;
        }
        false
    }

    /// `c` without the group it inherited from an enclosing definition, unless `keep`.
    pub(crate) fn drop_inherited(&self, mut c: Conjunct, keep: bool) -> Conjunct {
        if !keep && self.groups.is_inherited(c.close.group) {
            c.close.group = GroupId::NONE;
        }
        c
    }

    /// Unifies the conjuncts of `w` into the vertex being expanded.
    pub(crate) fn add_vertex(&mut self, ctx: &mut NodeCtx, w: VertexId, close: CloseCtx, pos: Pos) {
        // Inside a disjunct of `w`, `w` is that disjunct (`c: c & {y: 3} | {z: 3}`).
        let w = self.current_disjunct(w, ctx.v);
        if w == ctx.v || ctx.seen.contains(&(w, close)) {
            ctx.progress += 1;
            return;
        }
        let first = ctx.seen.iter().find(|(x, _)| *x == w).map(|&(_, c)| c);
        if let Some(old) = first
            && (!close.open || ctx.seen.iter().filter(|(x, _)| *x == w).count() >= 3)
        {
            // Unifying `w` again is exponential on shared graphs; its declarations only need
            // to be allowed by the new groups too.
            ctx.progress += 1;
            let keep = self.keeps_closedness(w);
            for c in self.store.v(w).conjuncts.clone() {
                let c = self.drop_inherited(c, keep);
                let n = self.combine_ctx(c.close, close).group;
                let o = self.combine_ctx(c.close, old).group;
                if n != o && !n.is_none() && !ctx.aliases.contains(&(n, o)) {
                    ctx.aliases.push((n, o));
                }
            }
            return;
        }
        // Go's `markCyclic`: a reference to an ancestor waits for a conjunct with a value of
        // its own; without one the vertex is a structural cycle.
        let mut close = close;
        if self.is_ancestor(w, ctx.v) && !self.inline_between(w, ctx.v) {
            ctx.ancestor_cycle = true;
            if !ctx.has_non_cycle {
                ctx.progress += 1;
                ctx.cyclic_conjuncts.push((w, close, pos));
                return;
            }
            close.cyclic = true;
        }
        ctx.seen.push((w, close));
        ctx.progress += 1;
        let cyclic = self.followed_above(ctx.v, w);
        // A cycle reached again through what a cycle brought in, in a vertex with nothing
        // else (no data below `tail: #list | *null`), only unrolls further.
        if cyclic && close.cyclic && (self.store.v(ctx.v).conjuncts.iter()).all(|c| c.close.cyclic)
        {
            let b = Bottom::new(ErrCode::StructuralCycle, "structural cycle");
            self.add_err(ctx.v, b.arc());
            return;
        }
        if cyclic {
            ctx.cyclic = true;
        } else {
            ctx.noncyclic = true;
        }
        let close = CloseCtx {
            cyclic: close.cyclic || cyclic,
            ..close
        };
        // What a cyclic reference brings in is cyclic too (`foo?: Foo` inside `Foo`, printed
        // with `eval -O`, would otherwise unfold forever).
        let noncyclic = ctx.noncyclic;
        self.store.vm(ctx.v).extra().followed.push(w);
        let conjuncts = self.store.v(w).conjuncts.clone();
        if conjuncts.is_empty() {
            self.add_computed(ctx, w, close);
            return;
        }
        if self.copying.contains(&w) {
            // Inside an inline value (`total: list.Sum([for v in s {v}])` inside `s`) the
            // cycle only builds new copies: structural. Otherwise a reference cycle, which a
            // concrete conjunct may still resolve (`X: b1, X: 5.0`).
            let code = if self.inline_between(VertexId(0), ctx.v) {
                ErrCode::StructuralCycle
            } else {
                ErrCode::Cycle
            };
            let b = Bottom::new(code, "structural cycle").at(pos);
            self.add_err(ctx.v, b.arc());
            return;
        }
        self.copying.push(w);
        let copied = conjuncts.len();
        let keep = self.keeps_closedness(w);
        for c in conjuncts {
            let c = self.drop_inherited(c, keep);
            let close = self.combine_ctx(c.close, close);
            self.add_conjunct(
                ctx,
                Conjunct {
                    expr: c.expr,
                    env: c.env,
                    close,
                },
            );
        }
        self.copying.pop();
        if let Some(path) = self.path_below(ctx.v, w) {
            ctx.embeds.push((path, copied, close));
        }
        // ponytail: only for optional fields, where Go stops expanding a cycle; elsewhere
        // `followed_above` also flags references from an embedding parent (root5).
        if cyclic && self.store.v(ctx.v).arc_type == crate::ir::ArcType::Optional {
            ctx.noncyclic = noncyclic;
        }
    }

    /// Unifies a value into the vertex being expanded.
    pub(crate) fn add_value(&mut self, ctx: &mut NodeCtx, val: Value, close: CloseCtx, pos: Pos) {
        ctx.progress += 1;
        let origin = ctx.origin.take();
        match val {
            Value::Top => {
                ctx.has_top = true;
                ctx.update_cyclic_status(close);
            }
            Value::Vertex(w) => {
                if !self.store.v(w).conjuncts.is_empty() && self.store.v(w).forward.is_none() {
                    // A value with conjuncts (temporary or field): unify its conjuncts.
                    self.add_vertex(ctx, w, close, pos);
                    return;
                }
                self.expand(w);
                let w = self.store.deref(w);
                if self.store.v(w).is_disjunction {
                    ctx.update_cyclic_status(close);
                    let terms: Vec<(Conjunct, bool)> = self
                        .store
                        .v(w)
                        .disjuncts()
                        .iter()
                        .map(|d| {
                            (
                                Conjunct {
                                    expr: ConjExpr::Value(d.value.clone()),
                                    env: crate::store::EnvId(0),
                                    close,
                                },
                                d.mode == crate::kind::DefaultMode::Is,
                            )
                        })
                        .collect();
                    let has_defaults = terms.iter().any(|t| t.1);
                    let key = origin.map_or(DisjKey::Value(w), |e| Self::disj_key(ctx, e));
                    if let Some(i) = self.choice(ctx.v, key) {
                        if let Some((c, _)) = terms.into_iter().nth(i) {
                            self.add_conjunct(ctx, c);
                        }
                        return;
                    }
                    if self.deferred(ctx.v, key) {
                        return;
                    }
                    ctx.disjunctions.push(Disj {
                        key,
                        terms,
                        has_defaults,
                    });
                    return;
                }
                if self.store.v(w).conjuncts.is_empty() {
                    ctx.update_cyclic_status(close);
                    self.add_computed(ctx, w, close);
                } else {
                    self.add_vertex(ctx, w, close, pos);
                }
            }
            other => {
                if !matches!(other, Value::Bottom(_)) {
                    ctx.update_cyclic_status(close);
                }
                // Go's `insertValueConjunct`: `!=null` and validators of any kind are
                // top-like, so an enclosing literal with embeddings is not made a struct.
                if match &other {
                    Value::Bound(BoundOp::Ne, x) => matches!(**x, Value::Null),
                    // Go's `BuiltinValidator.Kind`: the kind of its first parameter.
                    Value::Validator(vd) => self
                        .registry
                        .func(vd.func)
                        .is_some_and(|f| f.params.first() == Some(&Kind::TOP)),
                    _ => false,
                } {
                    ctx.has_top = true;
                }
                // A validator taking schemas (`matchN`) leaves the fields to them: Go opens the
                // struct it is in.
                if let Value::Validator(vd) = &other
                    && !close.group.is_none()
                    && self.registry.func(vd.func).is_some_and(|f| f.raw)
                {
                    self.declare_open(ctx.v, close.group);
                }
                self.meet(ctx.v, other, pos);
            }
        }
    }

    /// Unifies an already evaluated vertex without conjuncts (a builtin result).
    fn add_computed(&mut self, ctx: &mut NodeCtx, w: VertexId, close: CloseCtx) {
        let v = ctx.v;
        let wx = self.store.v(w).clone();
        if let Some(e) = wx.err {
            self.add_err(v, e);
        }
        if let Some(s) = wx.scalar {
            self.meet(v, s, Pos::NONE);
        } else if wx.kind != crate::kind::Kind::TOP && !wx.is_struct && !wx.is_list {
            self.meet(v, Value::Basic(wx.kind), Pos::NONE);
        }
        if let Some(ex) = &wx.extra {
            for (c, p) in ex.constraints.clone() {
                self.meet(v, c, p);
            }
            for a in &ex.allowed {
                self.ensure_groups(v, a.group);
                for &l in &a.labels {
                    self.declare_label(v, a.group, l);
                }
                if a.open {
                    self.declare_open(v, a.group);
                }
            }
        }
        let lit = wx.extra.as_ref().and_then(|e| e.literal);
        if wx.is_struct {
            self.mark_struct(v, Pos::NONE, lit);
        }
        if wx.is_list {
            self.mark_list(v, Pos::NONE, lit);
            let n = wx.arcs.len();
            if wx.list_open {
                self.store.vm(v).list_open = true;
            } else {
                let p = lit.map_or(Pos::NONE, |e| self.prog.pos(e));
                self.set_list_len(v, u32::try_from(n).unwrap_or(u32::MAX), p, true);
            }
        }
        for a in wx.arcs {
            let ax = self.store.v(a);
            let (label, at) = (ax.label, ax.arc_type);
            let cc = self.child_ctx(close, label, u32::MAX);
            self.insert_field(
                v,
                label,
                at,
                Conjunct {
                    expr: ConjExpr::Value(Value::Vertex(a)),
                    env: crate::store::EnvId(0),
                    close: cc,
                },
                close.group,
            );
        }
    }
}
