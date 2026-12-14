//! Struct fields: struct literals, dynamic fields, pattern constraints and arcs.

use crate::engine::Engine;
use crate::engine::unify::{CompOutput, NodeCtx, Pending};
use crate::error::Bottom;
use crate::ir::{ArcType, Decl, ExprId, Ir, Pos, StructId};
use crate::label::Label;
use crate::store::{
    CloseCtx, ConjExpr, Conjunct, EnvId, GroupId, Pattern, PatternFilter, Status, VertexId,
};
use crate::value::Value;

/// The first read that fixed the set of fields (Go's frozenBy).
#[derive(Clone, Copy, Debug)]
pub(super) enum FieldRead {
    Iteration(Pos),
    Reference(Pos),
}

#[derive(Clone, Debug)]
pub(super) struct FrozenFields {
    pub(super) by: FieldRead,
    pub(super) labels: crate::hash::FxSet<Label>,
}

impl crate::ir::StructLit {
    pub(super) fn has_embed(&self) -> bool {
        self.decls
            .iter()
            .any(|d| matches!(d, Decl::Embed(_) | Decl::Comprehension(_)))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct LegacyScope {
    pub(super) groups: Vec<(GroupId, u32)>,
    pub(super) literals: Vec<(StructId, EnvId, u32)>,
}

impl NodeCtx {
    pub(super) fn note_embedding(&mut self, eng: &Engine, mut close: CloseCtx) -> CloseCtx {
        if (close.def.embedding != 0 || (close.def.outer != 0 && close.from_def))
            && !close.group.is_none()
        {
            let groups = &mut self.legacy.entry(close.def.outer).or_default().groups;
            // Nested literals and comprehensions can repeat a requirement.
            // Its fields inherit the embedding that introduced the group.
            for &(group, embed) in groups.iter() {
                if group == close.group && eng.within_embedding(embed, close.def.embedding) {
                    close.def.embedding = embed;
                    return close;
                }
            }
            groups.push((close.group, close.def.embedding));
        }
        close
    }
}

impl Engine {
    /// A host value retains its own environment in a generated literal.
    pub(crate) fn literal_expr(&self, id: ExprId) -> ConjExpr {
        match self.prog.ir(id) {
            Ir::Vertex(w) => ConjExpr::value(Value::Vertex(*w)),
            _ => ConjExpr::Expr(id),
        }
    }

    pub(super) fn has_ellipsis(&self, expr: &ConjExpr) -> bool {
        let ConjExpr::Expr(e) = expr else {
            return false;
        };
        let Ir::Struct(s) = self.prog.ir(*e) else {
            return false;
        };
        self.prog
            .strukt(*s)
            .decls
            .iter()
            .any(|d| matches!(d, Decl::Ellipsis))
    }

    /// Reserve the arc in scheduling order. Until a conjunct is inserted,
    /// its presence stays unknown and readers must wait for the producer.
    pub(super) fn field_arc(&mut self, v: VertexId, label: Label) -> VertexId {
        if let Some(a) = self.store.arc(v, label) {
            return a;
        }
        let a = self.store.push_arc(v, label);
        self.stat_alloc(a);
        a
    }

    /// Go's pushDownDeps reserves literal labels in both branches. Only
    /// declarations that cannot be pushed down block the enclosing scope.
    fn push_down_deps(
        &mut self,
        output: &mut CompOutput,
        v: VertexId,
        body: ExprId,
        fallback: Option<ExprId>,
    ) {
        for expr in std::iter::once(body).chain(fallback) {
            let Ir::Struct(sid) = *self.prog.ir(expr) else {
                output.value = true;
                // Go ADT values cannot supply fields. Expressions such as
                // calls and list literals need both completion conditions.
                output.field_conjuncts |= !matches!(
                    self.prog.ir(expr),
                    Ir::Null
                        | Ir::Bool(_)
                        | Ir::Num(_)
                        | Ir::Str(_)
                        | Ir::Bytes(_)
                        | Ir::Top
                        | Ir::Basic(_)
                        | Ir::Builtin(_)
                        | Ir::Bottom(_)
                        | Ir::Vertex(_)
                );
                continue;
            };
            if !self.prog.struct_lets(sid).is_empty() {
                output.field_conjuncts = true;
            }
            for i in 0..self.prog.strukt(sid).decls.len() {
                let decl = &self.prog.strukt(sid).decls[i];
                match decl {
                    Decl::Field { label, value, .. } => {
                        let value = *value;
                        let label = *label;
                        output.reserved = true;
                        self.record_reservation(v, label);
                        let a = self.field_arc(v, label);
                        if self.store.v(a).status != Status::Final {
                            crate::engine::grow_stack(|| {
                                self.push_down_deps(&mut CompOutput::default(), a, value, None);
                            });
                        }
                    }
                    Decl::Comprehension(c) => {
                        let (body, fallback) = (c.body, c.fallback);
                        crate::engine::grow_stack(|| {
                            self.push_down_deps(output, v, body, fallback);
                        });
                    }
                    Decl::Embed(body) => {
                        // An embedded literal reserves fields in this same scope.
                        let body = *body;
                        crate::engine::grow_stack(|| self.push_down_deps(output, v, body, None));
                    }
                    _ => output.field_conjuncts = true,
                }
            }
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
        pos: Pos,
    ) {
        // A lookup or an inactive comprehension can reserve an arc without
        // declaring it. Count the label when its first declaration arrives.
        if self.stop_reason().is_some() {
            return;
        }
        let arcs = &self.store.v(v).arcs;
        if arcs.len() >= self.size_limits.max_struct_fields
            && label.as_index().is_none()
            && at != ArcType::NotPresent
            && self
                .store
                .arc(v, label)
                .is_none_or(|a| self.store.v(a).arc_type == ArcType::NotPresent)
        {
            let count = arcs
                .iter()
                .filter(|&&a| {
                    let x = self.store.v(a);
                    x.arc_type != ArcType::NotPresent && x.label.as_index().is_none()
                })
                .count();
            if let Err(b) = self.check_struct_size(count + 1) {
                self.add_err(v, b);
                return;
            }
        }
        let a = self.field_arc(v, label);
        // A finalized arc has no node context to accept another conjunct.
        if self.store.v(a).status == Status::Final {
            return;
        }
        let late = self
            .frozen_fields
            .get(&v)
            .filter(|f| self.store.v(a).conjuncts.is_empty() && !f.labels.contains(&label))
            .map(|f| f.by);
        // A synchronous notification and the source walk can deliver
        // the same declaration. Go's findConjunct compares both the
        // expression and its environment. Keep the new permissions below.
        let duplicate = self.store.v(a).conjuncts.iter().any(|old| {
            matches!((&old.expr, &c.expr), (ConjExpr::Expr(x), ConjExpr::Expr(y)) if x == y)
                && self.env_equal(old.env, c.env)
        });
        self.prepare_arc(a);
        if !duplicate {
            self.append_arc_conjunct(a, c);
        } else if let Some((n, mut ctx)) = self
            .store
            .vm(a)
            .extra
            .as_mut()
            .and_then(|ex| ex.scheduled.take())
        {
            // Go's insertConjunct schedules each delivery on a live
            // receiver, even when findConjunct kept the original entry.
            crate::engine::grow_stack(|| self.add_conjunct(&mut ctx, c));
            let x = self.store.vm(a);
            x.status = Status::Unprocessed;
            x.extra().scheduled = Some((n, ctx));
        }
        if let Some(by) = late {
            // Go's getArc reports the first field-set read.
            let n = label.selector(&self.int);
            let (at, action) = match by {
                FieldRead::Iteration(at) => (at, "iterated over by comprehension"),
                FieldRead::Reference(at) => (at, "referenced"),
            };
            let b = Bottom::eval(format!(
                "adding field {n} not allowed as field set was already {action}"
            ))
            .at(pos)
            .primary_if_placed()
            .at(at);
            self.add_err(v, b.arc());
            self.store.vm(a).arc_type = ArcType::NotPresent;
            return;
        }
        let ax = self.store.vm(a);
        ax.arc_type = ax.arc_type.unify(at);
        if !group.is_none() {
            self.declare_label(v, group, label);
        }
    }

    /// Reopen the receiver, never the value it published. The original
    /// scheduler still owns its references, declarations and child arcs.
    fn prepare_arc(&mut self, a: VertexId) {
        if self.store.v(a).status != Status::Expanded {
            return;
        }
        self.resume_cycle(a);
        let x = self.store.vm(a);
        let Some(ex) = &mut x.extra else { return };
        let Some((_, ctx)) = &mut ex.scheduled else {
            return;
        };
        if x.shared && ctx.share.is_some() {
            x.forward = None;
            x.shared = false;
            x.closed_shared = false;
            x.opened_shared = false;
            x.closed_recursive = ctx.closed_before_share;
        }
        ex.field_set_failed = false;
        x.fields_known = false;
        x.status = Status::Unprocessed;
    }

    pub(crate) fn add_arc_conjunct(&mut self, a: VertexId, c: Conjunct) {
        self.prepare_arc(a);
        self.append_arc_conjunct(a, c);
    }

    fn append_arc_conjunct(&mut self, a: VertexId, c: Conjunct) {
        let arc = self.store.vm(a);
        // Most fields have one or two declarations. Vec otherwise starts with four
        // full conjuncts, including their environments and closedness state.
        if arc.conjuncts.len() < 2 {
            arc.conjuncts.reserve_exact(1);
        }
        arc.conjuncts.push(c);
        if arc.status == Status::Unprocessed
            && arc.extra.as_ref().is_some_and(|ex| ex.scheduled.is_some())
        {
            // A loop variable can read this arc before the next parent lookup.
            self.schedule_arc(a);
        }
        let Some(extra) = &self.store.v(a).extra else {
            return;
        };
        for receiver in extra.receivers.clone() {
            let x = self.store.v(receiver);
            if x.status > Status::Expanded {
                continue;
            }
            let Some(k) = x
                .extra
                .as_ref()
                .and_then(|ex| ex.scheduled.as_ref())
                .and_then(|(_, ctx)| ctx.embeds.iter().position(|&(w, ..)| w == a))
            else {
                continue;
            };
            self.prepare_arc(receiver);
            let Some((n, mut ctx)) = self.store.vm(receiver).extra().scheduled.take() else {
                continue;
            };
            let outer = self.notifying.replace((receiver, a));
            crate::engine::grow_stack(|| self.copy_new_conjuncts(&mut ctx, k));
            self.notifying = outer;
            self.store.vm(receiver).extra().scheduled = Some((n, ctx));
        }
    }

    /// Marks `v` as a struct, written as literal `lit` if known.
    pub(crate) fn mark_struct(&mut self, v: VertexId, pos: Pos, lit: Option<ExprId>, def: u32) {
        self.meet_kind_only(v, crate::kind::Kind::STRUCT, lit, pos, def);
        self.store.vm(v).is_struct = true;
    }

    /// Marks `v` as a list, written as literal `lit` if known.
    pub(crate) fn mark_list(&mut self, v: VertexId, pos: Pos, lit: Option<ExprId>, def: u32) {
        self.meet_kind_only(v, crate::kind::Kind::LIST, lit, pos, def);
        self.store.vm(v).is_list = true;
    }

    pub(crate) fn add_struct(
        &mut self,
        ctx: &mut NodeCtx,
        sid: StructId,
        lit_expr: crate::ir::ExprId,
        env: EnvId,
        close: CloseCtx,
        pos: Pos,
    ) {
        ctx.progress += 1;
        let v = ctx.v;
        let lit = self.prog.strukt(sid);
        let has_embed = lit.has_embed();
        let closed_lit = lit.closed;
        let legacy_lang = lit.legacy_embed;
        let legacy = legacy_lang && has_embed;
        let n = lit.decls.len();
        // A preceding embedding can set the kind before the first field.
        // Match Go's scheduleStruct order when reporting a conflict.
        let mark_literal = |engine: &mut Self, base_known: bool| {
            if base_known {
                engine.meet_kind_only(
                    v,
                    crate::kind::Kind::STRUCT,
                    Some(lit_expr),
                    pos,
                    close.def.id,
                );
            } else {
                engine.mark_struct(v, pos, Some(lit_expr), close.def.id);
            }
        };
        let env2 = self.new_env(Some(env), v);
        // Go's `CloseInfo.FromDef`: added through a definition, whose group closes recursively
        // (`close()` closes once and is not one).
        let from_def =
            self.groups.closing(close.group) == crate::engine::closedness::Closing::Recursively;
        let ex = self.store.vm(v).extra();
        if let Some(r) = ex.structs.iter_mut().find(|r| r.sid == sid) {
            r.repeats += 1;
            r.repeat_envs.push(env2);
            // Go's `AddStruct`: from a definition only if every addition was.
            r.from_def &= from_def;
        } else {
            // Most vertices have one or two contributing struct literals.
            if ex.structs.is_empty() {
                ex.structs.reserve_exact(2);
            }
            ex.structs.push(crate::store::StructRec {
                lit: lit_expr,
                sid,
                comp: ctx.comp,
                repeats: 0,
                env: env2,
                repeat_envs: Vec::new(),
                from_def,
            });
        }
        let mut close = close;
        if closed_lit {
            close.group = self.groups.closed_literal(close.group);
            // Go's `closedScope`.
            close.def = self.new_def(close.def, pos);
            close.def.stat = self.stat_literal(ctx, close.def.stat);
        } else if has_embed
            && legacy_lang
            && close.def.outer == 0
            && close.def.embedding == 0
            && self.store.v(v).parent.is_some()
        {
            // Go's `splitStruct` (not for files).
            close.def = self.new_def(close.def, pos);
            close.def.outer = close.def.id;
        }
        // Go's `injectEmbedNode`: before v0.18, an embedding is a scope of its own.
        let embed_ctx = |eng: &mut Self, at: Option<Pos>| {
            let mut c = close;
            if legacy_lang {
                c.def = eng.new_def(c.def, at.unwrap_or(Pos::NONE));
                c.def.embedding = c.def.id;
            }
            c
        };
        self.ensure_groups(v, close.group);
        let close = ctx.note_embedding(self, close);
        for idx in 0..n {
            if self.stop_reason().is_some() {
                return;
            }
            self.note_let_arcs(env2, sid, idx, close.via);
            let decl = self.prog.strukt(sid).decls[idx].clone();
            match decl {
                Decl::Field {
                    label, arc, value, ..
                } => {
                    if label.is_regular() && arc == ArcType::Member {
                        mark_literal(self, ctx.base_known);
                    }
                    let mut cc = self.child_ctx(close, label, v.0);
                    if arc == ArcType::Optional {
                        cc.set_optional();
                    }
                    self.insert_field(
                        v,
                        label,
                        arc,
                        Conjunct {
                            expr: self.literal_expr(value),
                            env: env2,
                            close: cc,
                        },
                        close.group,
                        pos,
                    );
                }
                // Go's `scheduleStruct`: a dynamic field is a task (`handleDynamic`).
                Decl::Dynamic { arc, .. } => {
                    if arc == ArcType::Member {
                        mark_literal(self, ctx.base_known);
                    }
                    ctx.queue_task(crate::engine::sched::Task::Dynamic {
                        sid,
                        idx,
                        env: env2,
                        close,
                        chain: self.copying.clone(),
                    });
                }
                Decl::Pattern { filter, value } => {
                    let mut pc = close;
                    pc.set_optional();
                    ctx.queue_task(crate::engine::sched::Task::Pattern(Pattern {
                        filter,
                        value,
                        env: env2,
                        close: pc,
                    }));
                }
                Decl::Ellipsis => {
                    if !close.group.is_none() {
                        self.declare_open(v, close.group);
                    }
                }
                // Go's `scheduleStruct`: in declaration order; what must wait (references,
                // calls, operators) waits as a task (`sched.rs`).
                Decl::Embed(x) => {
                    let at =
                        (!matches!(self.prog.ir(x), Ir::Binary { .. })).then(|| self.prog.pos(x));
                    let close = embed_ctx(self, at);
                    self.add_expr(ctx, x, env2, close);
                }
                Decl::Comprehension(c) => {
                    let mut output = CompOutput::default();
                    self.push_down_deps(&mut output, v, c.body, c.fallback);
                    let close = embed_ctx(self, Some(c.pos));
                    self.store
                        .vm(ctx.v)
                        .comps_mut()
                        .active
                        .push((c.body, c.fallback));
                    let task = Pending::Comp {
                        comp: Box::new(c),
                        env: env2,
                        close,
                    };
                    ctx.comps.push_back((task, output));
                }
            }
        }
        if !has_embed {
            mark_literal(self, ctx.base_known);
        }
        self.note_let_arcs(env2, sid, n, close.via);
        // Declarations in the same outer scope contribute evidence even
        // when they came from different files or repeated field literals.
        let outer = close.def.outer;
        if legacy
            || self.prog.file_lits.contains(&lit_expr)
            || (outer != 0 && close.def.id == outer)
            || (close.def.embedding != 0 && (close.group.is_none() || ctx.comp != 0))
        {
            ctx.legacy
                .entry(outer)
                .or_default()
                .literals
                .push((sid, env2, close.def.embedding));
        }
    }

    /// Records the `let` clauses of `sid` written before its `idx`-th declaration where Go's
    /// `scheduleStruct` inserts their arcs, for the field order (`order.rs`).
    fn note_let_arcs(&mut self, env: EnvId, sid: StructId, idx: usize, via: Option<ExprId>) {
        let parent = self.store.env(env).vertex;
        for i in 0..self.prog.struct_lets(sid).len() {
            let (at, id) = self.prog.struct_lets(sid)[i];
            if at as usize != idx {
                continue;
            }
            // Go creates the raw arc at declaration time. Cycle detection
            // can follow its conjunct before the first read evaluates it.
            let raw = self.let_vertex(env, id);
            let x = self.store.vm(parent);
            let n = x.arcs.len();
            let ex = x.extra();
            if let Some(arc) = ex.let_arcs.iter_mut().find(|l| l.id == id) {
                arc.env = None;
                arc.via.push(via);
            } else {
                if ex.let_arcs.is_empty() {
                    ex.let_arcs.reserve_exact(1);
                }
                ex.let_arcs.push(crate::store::LetArc {
                    id,
                    at: n,
                    env: Some(env),
                    via: vec![via],
                });
                self.stat_alloc(raw);
            }
        }
    }

    /// Go's containsDefID follows the parent scopes of an embedding.
    fn within_embedding(&self, parent: u32, mut child: u32) -> bool {
        if parent == 0 {
            return child == 0;
        }
        while child != 0 && child != parent {
            child = self.defs[child as usize].0;
        }
        child == parent
    }

    /// Before v0.18, a struct embedding a definition stays open to its own fields: declare
    /// them in every group the embeddings brought in.
    pub(super) fn allow_own_fields(&mut self, v: VertexId, scope: &LegacyScope) {
        // Separate embeddings contribute evidence for one another. The
        // operands of a conjunction in a single embedding do not.
        if scope.groups.is_empty() {
            return;
        }
        let allowed = self.store.v(v).allowed().to_vec();
        for &(g, embed) in &scope.groups {
            // An ellipsis already permits sibling fields. Assigning them to
            // this group would incorrectly close their children (filterTop).
            if allowed.iter().any(|a| a.group == g && a.open) {
                continue;
            }
            // An unembedded definition can supply evidence to its siblings,
            // but still checks all its own requirements.
            if embed == 0 {
                continue;
            }
            for &(h, sibling) in &scope.groups {
                if g != h
                    && !self.within_embedding(embed, sibling)
                    && let Some(a) = allowed.iter().find(|a| a.group == h)
                {
                    self.add_allowed(v, g, a);
                }
            }
            for &(sid, env, embedding) in &scope.literals {
                if !self.within_embedding(embed, embedding) {
                    self.allow_literal_fields(v, sid, g, env);
                }
            }
        }
    }

    fn allow_literal_fields(&mut self, v: VertexId, sid: StructId, g: GroupId, env: EnvId) {
        let decls = self.prog.strukt(sid).decls.clone();
        for d in &decls {
            match d {
                Decl::Field { label, value, .. } => {
                    self.declare_label(v, g, *label);
                    // The field's own value is declared in the embedded definition's
                    // group too, so its fields are allowed recursively.
                    let child = self.groups.child(g, *label);
                    if let Some(a) = self.store.arc(v, *label) {
                        // In a struct scope an embedded declaration carries
                        // the requirement into the child. Keep its siblings
                        // separate so a nested ellipsis can open the scope.
                        // Files have no enclosing struct to supply that evidence.
                        let conjuncts = &mut self.store.vm(a).conjuncts;
                        if conjuncts.iter().any(|c| {
                            c.close.group == child
                                && c.close.def.outer != 0
                                && c.close.def.embedding != 0
                        }) {
                            continue;
                        }
                        let mut changed = false;
                        for c in conjuncts {
                            if matches!(c.expr, ConjExpr::Expr(e) if e == *value)
                                && c.env == env
                                && c.close.group != child
                                && self.groups.includes(child, c.close.group)
                            {
                                c.close.group = child;
                                changed = true;
                            }
                        }
                        // A selector may already have scheduled this literal
                        // before its sibling supplied the closing definition.
                        if changed
                            && let Some(lit) = self
                                .store
                                .v(a)
                                .extra
                                .as_ref()
                                .and_then(|ex| ex.structs.iter().find(|r| r.lit == *value))
                            && let Some(scope) = std::iter::once(lit.env)
                                .chain(lit.repeat_envs.iter().copied())
                                .find(|&e| self.store.env(e).up == Some(env))
                        {
                            let sid = lit.sid;
                            crate::engine::grow_stack(|| {
                                self.allow_literal_fields(a, sid, child, scope);
                            });
                        }
                    }
                }
                // The fields a dynamic field made, whatever their labels.
                Decl::Dynamic { value, .. } => {
                    let arcs = self.store.v(v).arcs.clone();
                    for a in arcs {
                        let made = (self.store.v(a).conjuncts.iter())
                            .any(|c| matches!(c.expr, ConjExpr::Expr(e) if e == *value));
                        if made {
                            let label = self.store.v(a).label;
                            self.declare_label(v, g, label);
                        }
                    }
                }
                Decl::Ellipsis => {
                    self.declare_open(v, g);
                }
                Decl::Pattern { filter, value } => {
                    for i in 0..self.store.v(v).patterns().len() {
                        let p = &self.store.v(v).patterns()[i];
                        if p.filter == *filter && p.value == *value {
                            self.declare_pattern(v, g, u32::try_from(i).unwrap_or(u32::MAX));
                        }
                    }
                }
                Decl::Embed(_) | Decl::Comprehension(_) => {}
            }
        }
    }

    pub(crate) fn add_dynamic(
        &mut self,
        ctx: &mut NodeCtx,
        sid: StructId,
        idx: usize,
        env: EnvId,
        close: CloseCtx,
    ) {
        let Some(Decl::Dynamic { key, arc, value }) = self.prog.strukt(sid).decls.get(idx).cloned()
        else {
            return;
        };
        self.nil_lookup = None;
        let raw = self.parked(ctx, |s| {
            crate::engine::grow_stack(|| {
                s.eval_expr_inner(key, env, super::expr::ReadMode::DynamicKey)
            })
        });
        // Go's `processDynamic`: a key that is no value yet, without an error (a lookup in
        // `attemptOnly` mode of a field its vertex may still declare), drops the field.
        if let (Value::Bottom(b), Some(n)) = (&raw, self.nil_lookup.take())
            && std::sync::Arc::ptr_eq(b, &n)
        {
            return;
        }
        // Go's dynamic field task (tasks.go): errors at the key.
        let kpos = self.prog.pos(key);
        // processDynamic cannot commit a label from a composite that
        // is still evaluating. Its embeddings may yet supply a scalar.
        if let Value::Vertex(w) = raw
            && let x = self.store.v(self.store.deref(w))
            && x.status < Status::Finalizing
            && (x.is_struct || x.is_list || x.status == Status::Expanding || x.err.is_some())
        {
            let b = Bottom::incomplete("key value of dynamic field not yet known")
                .at(kpos)
                .primary_if_placed();
            self.add_err(ctx.v, b.arc());
            return;
        }
        let kv = self.concrete(&raw);
        let pending = Pending::Dynamic {
            sid,
            idx,
            env,
            close,
        };
        let label = match kv {
            Value::Str(s) => Label::string(&mut self.int, &s),
            Value::Bottom(b) => {
                self.defer(
                    ctx,
                    pending,
                    b.wrapped_at("invalid dynamic field key", kpos).arc(),
                );
                return;
            }
            other => {
                if !self.is_concrete_deep(&other) {
                    let s = self.fmt_value(&other);
                    let b = Bottom::incomplete(format!(
                        "key value of dynamic field must be concrete, found {s}"
                    ))
                    .at(kpos)
                    .primary_if_placed();
                    self.defer(ctx, pending, b.arc());
                    return;
                }
                // Go's ctx.Label(field.Key, v); integer labels are not supported yet.
                let b = match self.index_label(key, &raw, env, self.prog.pos(value)) {
                    Ok(_) => Bottom::eval("integer fields not supported")
                        .at(kpos)
                        .primary_if_placed()
                        .arc(),
                    Err(b) => b,
                };
                self.add_err(ctx.v, b);
                return;
            }
        };
        ctx.progress += 1;
        let env2 = self.store.new_env(crate::store::Env {
            label: Some(label),
            ..*self.store.env(env)
        });
        let cc = self.child_ctx(close, label, ctx.v.0);
        // Delivering the declaration can break sharing and subscribe
        // a child to this scheduler while its field set is still open.
        let v = ctx.v;
        self.parked(ctx, |s| {
            s.insert_field(
                v,
                label,
                arc,
                Conjunct {
                    expr: ConjExpr::Expr(value),
                    env: env2,
                    close: cc,
                },
                close.group,
                s.prog.pos(value),
            );
        });
    }

    /// As in Go's processPatternConstraint, keep all alternatives and
    /// retain a reference to a still-expanding schema.
    fn eval_pattern_filter(&mut self, filter: PatternFilter, env: EnvId) -> PatternFilter<Value> {
        match filter {
            PatternFilter::List(start) => PatternFilter::List(start),
            PatternFilter::Field(e) => PatternFilter::Field(self.eval_with_source(
                e,
                env,
                super::expr::ReadMode::Schema,
                &mut None,
            )),
        }
    }

    /// Match explicit fields and list tails in their shared registration order.
    /// A concrete selector binds the dynamic label. `AnyIndex` uses Go's
    /// reserved `MaxIndex` when testing bounds but does not bind an alias.
    fn pattern_conjunct(
        &mut self,
        label: Label,
        filter: &PatternFilter<Value>,
        value: Option<ExprId>,
        env: EnvId,
        close: CloseCtx,
    ) -> Result<Option<Conjunct>, Bottom> {
        let Some(value) = value else {
            return Ok(None);
        };
        let any = matches!(label, Label::ANY_INDEX | Label::ANY_STRING);
        let env = match filter {
            PatternFilter::List(start) => {
                if label != Label::ANY_INDEX && label.as_index().is_none_or(|i| i < *start) {
                    return Ok(None);
                }
                env
            }
            PatternFilter::Field(filter) => {
                if !self
                    .matches_label(filter, label)
                    .map_err(|b| b.at(self.prog.pos(value)))?
                {
                    return Ok(None);
                }
                if any {
                    env
                } else {
                    self.store.new_env(crate::store::Env {
                        label: Some(label),
                        ..*self.store.env(env)
                    })
                }
            }
        };
        let close = if any {
            close
        } else {
            self.child_ctx(close, label, u32::MAX)
        };
        Ok(Some(Conjunct {
            expr: self.literal_expr(value),
            env,
            close,
        }))
    }

    pub(crate) fn matching_constraints(&mut self, v: VertexId, label: Label) -> Vec<Conjunct> {
        let Some(checks) = self.store.v(v).checks() else {
            return Vec::new();
        };
        let patterns: Vec<_> = checks.ordered_patterns().collect();
        patterns
            .into_iter()
            .filter_map(|(filter, value, env, close)| {
                let filter = self.eval_pattern_filter(filter, env);
                self.pattern_conjunct(label, &filter, value, env, close)
                    .ok()
                    .flatten()
            })
            .collect()
    }

    pub(crate) fn apply_patterns(&mut self, v: VertexId, applied: &mut Vec<usize>) {
        let Some(checks) = self.store.v(v).checks() else {
            return;
        };
        if checks.patterns.is_empty() && checks.list_rest.iter().all(|r| r.value.is_none()) {
            return;
        }
        let patterns: Vec<_> = checks.ordered_patterns().collect();
        // Filter evaluation can fail even without a label. A bound, in
        // contrast, is tested only when matching a concrete label.
        let patterns: Vec<_> = patterns
            .into_iter()
            .map(|(filter, value, env, close)| {
                let filter = self.eval_pattern_filter(filter, env);
                if let PatternFilter::Field(Value::Bottom(b)) = &filter {
                    self.add_err(v, b.clone());
                }
                (filter, value, env, close)
            })
            .collect();
        let arcs = self.store.v(v).arcs.clone();
        applied.resize(arcs.len(), 0);
        for (a, next) in arcs.into_iter().zip(applied) {
            let x = self.store.v(a);
            let label = x.label;
            if x.arc_type == ArcType::NotPresent
                || (!label.is_regular() && label.as_index().is_none())
            {
                continue;
            }
            let start = std::mem::replace(next, patterns.len());
            for &(ref filter, value, env, close) in patterns.iter().skip(start) {
                match self.pattern_conjunct(label, filter, value, env, close) {
                    Ok(Some(c)) => {
                        let outer = self.notifying.replace((a, v));
                        self.add_arc_conjunct(a, c);
                        self.notifying = outer;
                    }
                    Ok(None) => {}
                    Err(b) => self.add_err(v, b.arc()),
                }
            }
        }
    }

    pub(crate) fn pattern_matches(&mut self, v: VertexId, i: usize, label: Label) -> bool {
        let Some(p) = self.store.v(v).patterns().get(i) else {
            return false;
        };
        let filter = self.eval_expr(p.filter, p.env);
        self.matches_label(&filter, label).unwrap_or(false)
    }

    fn matches_label(&mut self, filter: &Value, label: Label) -> Result<bool, Bottom> {
        let name = match label {
            Label::ANY_STRING => Value::Basic(crate::kind::Kind::STRING),
            Label::ANY_INDEX => Value::int(i64::from(crate::Selector::MAX_INDEX + 1)),
            _ if label.is_regular() => Value::str(&label.name(&self.int)),
            _ => {
                let Some(i) = label.as_index() else {
                    return Ok(false);
                };
                Value::int(i64::from(i))
            }
        };
        self.value_admits(filter, &name)
    }
}

impl Engine {
    /// Embeds again what embedding an own field added to it (`t: {c, c: c: g: 1}` gives `t.c`
    /// a `g`, which `t` embeds too), until nothing changes.
    pub(crate) fn reembed(&mut self, ctx: &mut NodeCtx) -> bool {
        // Each round adds only the conjuncts that appeared since the last one; a field that
        // keeps growing through its own embedding is a structural cycle, which unification
        // reports and stops (`Engine::copying`).
        let mut changed = false;
        for k in 0..ctx.embeds.len() {
            let parents = &ctx.embeds[k].3;
            // A dynamic field or comprehension on a parent can add to
            // this very arc, even when its label was already present.
            for &p in parents.iter().rev() {
                if self.store.v(p).status == Status::Unprocessed {
                    self.expand(p);
                }
            }
            changed |= self.copy_new_conjuncts(ctx, k);
        }
        changed
    }

    /// Active and suspended receivers consume the same stream of declarations.
    fn copy_new_conjuncts(&mut self, ctx: &mut NodeCtx, k: usize) -> bool {
        let (w, n, close, _) = ctx.embeds[k];
        let all = &self.store.v(w).conjuncts;
        if all.len() <= n {
            return false;
        }
        ctx.embeds[k].1 = all.len();
        let keep = self.keeps_closedness(w, close.scope);
        let added = all[n..].to_vec();
        for c in added {
            let c = self.drop_inherited(c, keep);
            let close = self.combine_ctx(c.close, close);
            self.add_conjunct(ctx, Conjunct { close, ..c });
        }
        true
    }

    /// Subscribe up to the receiver or a shared ancestor still running
    /// its tasks. A different disjunction overlay has its own subscriptions.
    pub(super) fn embedding_parents(
        &self,
        receiver: VertexId,
        mut source: VertexId,
    ) -> Option<Vec<VertexId>> {
        let mut parents = Vec::new();
        while let Some(p) = self.store.v(source).parent {
            if self.store.v(source).is_disjunct {
                break;
            }
            // Static fields have their own producer tasks. Such a guard
            // need not subscribe to siblings whose declarations are known.
            let known = self.running_comp.is_some_and(|(v, ..)| v == p)
                && self
                    .parked
                    .iter()
                    .rev()
                    .find(|c| c.v == p)
                    .is_some_and(|c| c.queue.is_empty())
                && !self
                    .active_bodies(p)
                    .any(|b| self.produces(b, &[self.store.v(source).label], true));
            if !known && (p == receiver || self.task_running(p)) {
                return Some(parents);
            }
            parents.push(p);
            source = p;
        }
        None
    }
}
