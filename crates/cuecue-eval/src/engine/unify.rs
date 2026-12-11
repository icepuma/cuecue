//! Expansion: processing the conjuncts of a vertex (unification).

use std::sync::Arc;

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode, combine};
use crate::ir::{ArcType, Comprehension, Decl, ExprId, Ir, Pos, StructId};
use crate::label::Label;
use crate::store::{
    CloseCtx, ConjExpr, Conjunct, DisjKey, EnvId, GroupId, Pattern, Status, VertexId,
};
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
    /// The expression whose value is being added, to key value disjunctions stably.
    origin: Option<ExprId>,
    /// How often each disjunction expression was met (for [`DisjKey::Expr`]).
    occurrences: Vec<(ExprId, u32)>,
    /// A reference was followed to a vertex an ancestor also followed.
    cyclic: bool,
    /// Some conjunct did not come through such a cyclic reference.
    noncyclic: bool,
}

impl Engine {
    /// Processes all conjuncts of `v` (see module docs of `engine`).
    pub(crate) fn expand(&mut self, v: VertexId) {
        let v = self.store.deref(v);
        if self.store.v(v).status != Status::Unprocessed {
            return;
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
            progress: 0,
            origin: None,
            occurrences: Vec::new(),
            cyclic: false,
            noncyclic: false,
        };
        let conjuncts = self.store.v(v).conjuncts.clone();
        for c in conjuncts {
            self.add_conjunct(&mut ctx, c);
        }
        self.settle(&mut ctx);
        if ctx.cyclic && !ctx.noncyclic {
            let pos = self.conjunct_positions(v);
            let b = Bottom::new(ErrCode::StructuralCycle, "structural cycle").at_all(&pos);
            self.add_err(v, b.arc());
        }
        self.apply_patterns(v);
        self.apply_list_rest(v);
        for (new, old) in std::mem::take(&mut ctx.aliases) {
            self.copy_allowed(v, new, old);
        }
        self.check_closedness(v);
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

    /// Retries pending work and runs comprehensions until nothing changes.
    fn settle(&mut self, ctx: &mut NodeCtx) {
        for _ in 0..10_000 {
            let before = ctx.progress;
            let pending = std::mem::take(&mut ctx.pending);
            for (p, _) in pending {
                self.run_pending(ctx, p);
            }
            let comps = std::mem::take(&mut ctx.comps);
            for p in comps {
                self.run_pending(ctx, p);
            }
            if ctx.pending.is_empty() && ctx.comps.is_empty() {
                return;
            }
            if ctx.progress == before {
                break;
            }
        }
        for (_, b) in std::mem::take(&mut ctx.pending) {
            self.add_err(ctx.v, b);
        }
    }

    fn run_pending(&mut self, ctx: &mut NodeCtx, p: Pending) {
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
            Ir::Top => ctx.progress += 1,
            Ir::Struct(sid) => {
                let sid = *sid;
                self.add_struct(ctx, sid, env, close, pos);
            }
            Ir::List { .. } => self.add_list(ctx, e, env, close),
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
                    group: close.group,
                    open: true,
                };
                self.add_expr(ctx, x, env, close);
            }
            Ir::FieldRef { .. }
            | Ir::Selector { .. }
            | Ir::Index { .. }
            | Ir::LetRef { .. }
            | Ir::ValueRef { .. }
            | Ir::Import(_) => match self.resolve(e, env) {
                Ok(Some(w)) => self.add_vertex(ctx, w, close, pos),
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

    /// Unifies the conjuncts of `w` into the vertex being expanded.
    pub(crate) fn add_vertex(&mut self, ctx: &mut NodeCtx, w: VertexId, close: CloseCtx, pos: Pos) {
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
            for c in self.store.v(w).conjuncts.clone() {
                let n = self.combine_ctx(c.close, close).group;
                let o = self.combine_ctx(c.close, old).group;
                if n != o && !n.is_none() && !ctx.aliases.contains(&(n, o)) {
                    ctx.aliases.push((n, o));
                }
            }
            return;
        }
        if self.is_ancestor(w, ctx.v) {
            let b = Bottom::new(ErrCode::StructuralCycle, "structural cycle").at(pos);
            self.add_err(ctx.v, b.arc());
            return;
        }
        ctx.seen.push((w, close));
        ctx.progress += 1;
        if self.followed_above(ctx.v, w) {
            ctx.cyclic = true;
        } else {
            ctx.noncyclic = true;
        }
        self.store.vm(ctx.v).extra().followed.push(w);
        let conjuncts = self.store.v(w).conjuncts.clone();
        if conjuncts.is_empty() {
            self.add_computed(ctx, w, close);
            return;
        }
        for c in conjuncts {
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
    }

    /// Unifies a value into the vertex being expanded.
    pub(crate) fn add_value(&mut self, ctx: &mut NodeCtx, val: Value, close: CloseCtx, pos: Pos) {
        ctx.progress += 1;
        let origin = ctx.origin.take();
        match val {
            Value::Top => {}
            Value::Vertex(w) => {
                if !self.store.v(w).conjuncts.is_empty() && self.store.v(w).forward.is_none() {
                    // A value with conjuncts (temporary or field): unify its conjuncts.
                    self.add_vertex(ctx, w, close, pos);
                    return;
                }
                self.expand(w);
                let w = self.store.deref(w);
                if self.store.v(w).is_disjunction {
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
                    ctx.disjunctions.push(Disj {
                        key,
                        terms,
                        has_defaults,
                    });
                    return;
                }
                if self.store.v(w).conjuncts.is_empty() {
                    self.add_computed(ctx, w, close);
                } else {
                    self.add_vertex(ctx, w, close, pos);
                }
            }
            other => self.meet(ctx.v, other, pos),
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
        if wx.is_struct {
            self.mark_struct(v, Pos::NONE);
        }
        if wx.is_list {
            self.mark_list(v, Pos::NONE);
            let n = wx.arcs.len();
            if wx.list_open {
                self.store.vm(v).list_open = true;
            } else {
                self.set_list_len(v, u32::try_from(n).unwrap_or(u32::MAX), false);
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

    /// Adds a field conjunct to `v`'s arc `label`.
    pub(crate) fn insert_field(
        &mut self,
        v: VertexId,
        label: Label,
        at: ArcType,
        c: Conjunct,
        group: crate::store::GroupId,
    ) -> VertexId {
        let a = match self.store.arc(v, label) {
            Some(a) => a,
            None => self.store.push_arc(v, label),
        };
        self.add_arc_conjunct(a, c);
        let ax = self.store.vm(a);
        ax.arc_type = ax.arc_type.unify(at);
        if !group.is_none() {
            self.declare_label(v, group, label);
        }
        a
    }

    /// Adds a conjunct to an arc, re-evaluating the arc if it was already evaluated.
    pub(crate) fn add_arc_conjunct(&mut self, a: VertexId, c: Conjunct) {
        let st = self.store.v(a).status;
        self.store.vm(a).conjuncts.push(c);
        if st >= Status::Expanded {
            self.reset(a);
        }
    }

    /// Forgets the evaluation of `v`, keeping its conjuncts.
    pub(crate) fn reset(&mut self, v: VertexId) {
        let x = self.store.vm(v);
        let conjuncts = std::mem::take(&mut x.conjuncts);
        let (label, parent, at, dj) = (x.label, x.parent, x.arc_type, x.is_disjunct);
        let choices = x.extra.as_ref().map_or_default(|e| e.choices.clone());
        *x = crate::store::Vertex::new(label, parent);
        x.conjuncts = conjuncts;
        x.arc_type = at;
        x.is_disjunct = dj;
        if !choices.is_empty() {
            x.extra().choices = choices;
        }
    }

    pub(crate) fn mark_struct(&mut self, v: VertexId, pos: Pos) {
        self.meet_kind_only(v, crate::kind::Kind::STRUCT, "struct", pos);
        self.store.vm(v).is_struct = true;
    }

    pub(crate) fn mark_list(&mut self, v: VertexId, pos: Pos) {
        self.meet_kind_only(v, crate::kind::Kind::LIST, "list", pos);
        self.store.vm(v).is_list = true;
    }

    fn add_struct(
        &mut self,
        ctx: &mut NodeCtx,
        sid: StructId,
        env: EnvId,
        close: CloseCtx,
        pos: Pos,
    ) {
        ctx.progress += 1;
        let v = ctx.v;
        let lit = self.prog.strukt(sid);
        let has_embed = lit.decls.iter().any(|d| matches!(d, Decl::Embed(_)));
        let has_field = lit.decls.iter().any(|d| match d {
            Decl::Field { label, .. } => label.is_regular(),
            Decl::Dynamic { .. } | Decl::Pattern { .. } => true,
            _ => false,
        });
        let closed_lit = lit.closed;
        let legacy = lit.legacy_embed && has_embed;
        let n = lit.decls.len();
        if !has_embed || has_field {
            self.mark_struct(v, pos);
        }
        let env2 = self.new_env(Some(env), v);
        let mut close = close;
        if closed_lit {
            let g = self.groups.fresh(false);
            close.group = self.groups.nest(g, close.group);
        }
        self.ensure_groups(v, close.group);
        let groups_before = self.store.v(v).allowed().len();
        for idx in 0..n {
            let decl = self.prog.strukt(sid).decls[idx].clone();
            match decl {
                Decl::Field {
                    label, arc, value, ..
                } => {
                    let cc = self.child_ctx(close, label, sid.0);
                    self.insert_field(
                        v,
                        label,
                        arc,
                        Conjunct {
                            expr: ConjExpr::Expr(value),
                            env: env2,
                            close: cc,
                        },
                        close.group,
                    );
                }
                Decl::Dynamic { .. } => self.add_dynamic(ctx, sid, idx, env2, close),
                Decl::Pattern { filter, value } => {
                    let ex = self.store.vm(v).extra();
                    ex.patterns.push(Pattern {
                        filter,
                        value,
                        env: env2,
                        close,
                    });
                    let i = u32::try_from(ex.patterns.len() - 1).unwrap_or(u32::MAX);
                    if !close.group.is_none() {
                        self.declare_pattern(v, close.group, i);
                    }
                }
                Decl::Ellipsis => {
                    if !close.group.is_none() {
                        self.declare_open(v, close.group);
                    }
                }
                Decl::Embed(x) => self.add_expr(ctx, x, env2, close),
                Decl::Comprehension(c) => ctx.comps.push(Pending::Comp {
                    comp: Box::new(c),
                    env: env2,
                    close,
                }),
            }
        }
        if legacy {
            self.allow_own_fields(v, sid, groups_before);
        }
    }

    /// Before v0.18, a struct embedding a definition stays open to its own fields: declare
    /// them in every group the embeddings brought in.
    // ponytail: misses groups from embeddings deferred past this point; track per struct site
    // if a case needs it.
    fn allow_own_fields(&mut self, v: VertexId, sid: StructId, from: usize) {
        let groups: Vec<_> = self.store.v(v).allowed()[from..]
            .iter()
            .map(|a| a.group)
            .collect();
        let decls = self.prog.strukt(sid).decls.clone();
        for g in groups {
            for d in &decls {
                match d {
                    Decl::Field { label, .. } => self.declare_label(v, g, *label),
                    Decl::Dynamic { .. } | Decl::Comprehension(_) | Decl::Ellipsis => {
                        self.declare_open(v, g);
                    }
                    Decl::Pattern { .. } => {
                        let n = self
                            .store
                            .v(v)
                            .extra
                            .as_ref()
                            .map_or(0, |e| e.patterns.len());
                        for i in 0..n {
                            self.declare_pattern(v, g, u32::try_from(i).unwrap_or(u32::MAX));
                        }
                    }
                    Decl::Embed(_) => {}
                }
            }
        }
    }

    fn add_dynamic(
        &mut self,
        ctx: &mut NodeCtx,
        sid: StructId,
        idx: usize,
        env: EnvId,
        close: CloseCtx,
    ) {
        let Some(Decl::Dynamic {
            key,
            arc,
            value,
            pos,
        }) = self.prog.strukt(sid).decls.get(idx).cloned()
        else {
            return;
        };
        let kv = self.eval_expr(key, env);
        let kv = self.concrete(&kv);
        let label = match kv {
            Value::Str(s) => Label::string(&mut self.int, &s),
            Value::Bottom(b) => {
                let p = Pending::Dynamic {
                    sid,
                    idx,
                    env,
                    close,
                };
                self.defer(ctx, p, b);
                return;
            }
            other => {
                if !self.is_concrete_deep(&other) {
                    let s = self.fmt_value(&other);
                    let b = Bottom::incomplete(format!(
                        "invalid non-ground value {s} (must be concrete string)"
                    ))
                    .at(pos);
                    let p = Pending::Dynamic {
                        sid,
                        idx,
                        env,
                        close,
                    };
                    self.defer(ctx, p, b.arc());
                    return;
                }
                let k = self.kind_of(&other).name();
                let b = Bottom::eval(format!("invalid label type {k}")).at(pos);
                self.add_err(ctx.v, b.arc());
                return;
            }
        };
        ctx.progress += 1;
        let env2 = self.store.new_env(crate::store::Env {
            label: Some(label),
            ..*self.store.env(env)
        });
        let cc = self.child_ctx(close, label, sid.0);
        self.insert_field(
            ctx.v,
            label,
            arc,
            Conjunct {
                expr: ConjExpr::Expr(value),
                env: env2,
                close: cc,
            },
            close.group,
        );
    }

    /// Applies pattern constraints to the matching arcs of `v`.
    fn apply_patterns(&mut self, v: VertexId) {
        let n = self.store.v(v).patterns().len();
        if n == 0 {
            return;
        }
        let arcs = self.store.v(v).arcs.clone();
        for a in arcs {
            let label = self.store.v(a).label;
            if !label.is_regular() {
                continue;
            }
            for i in 0..n {
                if self.pattern_matches(v, i, label) {
                    let p = self.store.v(v).patterns()[i].clone();
                    let env = self.store.new_env(crate::store::Env {
                        label: Some(label),
                        ..*self.store.env(p.env)
                    });
                    let cc = self.child_ctx(p.close, label, u32::MAX);
                    self.add_arc_conjunct(
                        a,
                        Conjunct {
                            expr: ConjExpr::Expr(p.value),
                            env,
                            close: cc,
                        },
                    );
                }
            }
        }
    }

    /// Whether pattern `i` of `v` matches `label`.
    pub(crate) fn pattern_matches(&mut self, v: VertexId, i: usize, label: Label) -> bool {
        let Some(p) = self.store.v(v).patterns().get(i).cloned() else {
            return false;
        };
        let filter = self.eval_expr(p.filter, p.env);
        let name = Value::str(&label.name(&self.int));
        self.value_admits(&filter, &name)
    }
}
