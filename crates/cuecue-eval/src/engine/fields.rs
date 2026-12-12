//! Struct fields: struct literals, dynamic fields, pattern constraints and arcs.

use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::Bottom;
use crate::ir::{ArcType, BoundOp, Decl, ExprId, Ir, Pos, StructId};
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, Pattern, Status, VertexId};
use crate::value::Value;

impl crate::ir::StructLit {
    pub(super) fn has_embed(&self) -> bool {
        self.decls
            .iter()
            .any(|d| matches!(d, Decl::Embed(_) | Decl::Comprehension(_)))
    }
}

#[derive(Clone, Debug)]
pub(super) struct LegacyScope {
    outer: u32,
    pub(super) from: Option<usize>,
    pub(super) literals: Vec<(StructId, EnvId)>,
}

impl Engine {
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
            None => {
                let a = self.store.push_arc(v, label);
                self.stat_alloc(a);
                a
            }
        };
        let frozen = self
            .store
            .v(v)
            .extra
            .as_ref()
            .and_then(|e| e.frozen.clone());
        let late =
            frozen.filter(|(_, d)| self.store.v(a).conjuncts.is_empty() && !d.contains(&label));
        self.add_arc_conjunct(a, c);
        if let Some((by, _)) = late {
            // Go's `getArc` on a frozen field set.
            let n = label.name(&self.int);
            let pos = match self.store.v(a).conjuncts.last().map(|c| &c.expr) {
                Some(ConjExpr::Expr(e)) => self.prog.pos(*e),
                _ => Pos::NONE,
            };
            let b = Bottom::eval(format!(
                "adding field {n} not allowed as field set was already iterated over by comprehension"
            ))
            .at(pos)
            .primary_if_placed()
            .at(by);
            self.add_err(v, b.arc());
            self.store.vm(a).arc_type = ArcType::NotPresent;
            return a;
        }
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
        // The reset vertex is no longer a temporary ([`crate::store::Extra::temp_of`]).
        let in_temp = self
            .store
            .v(v)
            .parent
            .is_some_and(|p| self.store.v(p).in_temp);
        let x = self.store.vm(v);
        let conjuncts = std::mem::take(&mut x.conjuncts);
        let arcs = std::mem::take(&mut x.arcs);
        let (label, parent, at, dj) = (x.label, x.parent, x.arc_type, x.is_disjunct);
        let choices = x.extra.as_ref().map_or_default(|e| e.choices.clone());
        let deferred = x.extra.as_ref().map_or_default(|e| e.deferred.clone());
        let left = x.extra.as_ref().map(|e| e.left_mode);
        let attempt = x.extra.as_ref().is_some_and(|e| e.attempt_only);
        let closed = x.closed_recursive;
        *x = crate::store::Vertex::new(label, parent);
        x.closed_recursive = closed;
        x.in_temp = in_temp;
        x.conjuncts = conjuncts;
        x.arc_type = at;
        x.is_disjunct = dj;
        if !choices.is_empty() {
            x.extra().choices = choices;
        }
        if !deferred.is_empty() {
            x.extra().deferred = deferred;
        }
        if let Some(m) = left.filter(|&m| m != crate::kind::DefaultMode::Maybe) {
            x.extra().left_mode = m;
        }
        if attempt {
            x.extra().attempt_only = true;
        }
        self.store.recycle(arcs);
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
        // Go's `markStructLit`: a regular field, not an optional or required one.
        let has_field = lit.decls.iter().any(|d| match d {
            Decl::Field { label, arc, .. } => label.is_regular() && *arc == ArcType::Member,
            Decl::Dynamic { arc, .. } => *arc == ArcType::Member,
            // A pattern constrains whatever the embeddings are: `{[...], [int]: int}` is a list.
            _ => false,
        });
        let closed_lit = lit.closed;
        let legacy_lang = lit.legacy_embed;
        let legacy = legacy_lang && has_embed;
        let n = lit.decls.len();
        // A literal of only embeddings and comprehensions is what they yield
        // (`x: {if c {=~"^10"}}` is a string constraint); see `run_comprehension`.
        if !has_embed || has_field {
            self.mark_struct(v, pos, Some(lit_expr), close.def.id);
        }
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
        } else if has_embed
            && legacy_lang
            && close.def.outer == 0
            && !close.def.from_embed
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
                c.def.from_embed = true;
                if let Some(at) = at {
                    c.def = eng.new_def(c.def, at);
                }
            }
            c
        };
        self.ensure_groups(v, close.group);
        let groups_before = self.store.v(v).allowed().len();
        for idx in 0..n {
            self.note_let_arcs(env2, sid, idx, close.via);
            let decl = self.prog.strukt(sid).decls[idx].clone();
            match decl {
                Decl::Field {
                    label, arc, value, ..
                } => {
                    let mut cc = self.child_ctx(close, label, v.0);
                    if arc == ArcType::Optional {
                        cc.set_optional();
                    }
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
                // Go's `scheduleStruct`: a dynamic field is a task (`handleDynamic`).
                Decl::Dynamic { .. } => ctx.queue.push_back(crate::engine::sched::Task::Dynamic {
                    sid,
                    idx,
                    env: env2,
                    close,
                    chain: self.copying.clone(),
                }),
                Decl::Pattern { filter, value } => {
                    let mut pc = close;
                    pc.set_optional();
                    let ex = self.store.vm(v).extra();
                    ex.patterns.push(Pattern {
                        filter,
                        value,
                        env: env2,
                        close: pc,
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
                // Go's `scheduleStruct`: in declaration order; what must wait (references,
                // calls, operators) waits as a task (`sched.rs`).
                Decl::Embed(x) => {
                    let at =
                        (!matches!(self.prog.ir(x), Ir::Binary { .. })).then(|| self.prog.pos(x));
                    let close = embed_ctx(self, at);
                    self.add_expr(ctx, x, env2, close);
                }
                Decl::Comprehension(c) => {
                    let close = embed_ctx(self, Some(c.pos));
                    self.store.vm(ctx.v).extra().comps_active += 1;
                    ctx.comps.push(Pending::Comp {
                        comp: Box::new(c),
                        env: env2,
                        close,
                    });
                }
            }
        }
        self.note_let_arcs(env2, sid, n, close.via);
        // Declarations in the same outer scope contribute evidence even
        // when they came from different files or repeated field literals.
        let outer = close.def.outer;
        if legacy || (outer != 0 && close.def.id == outer) {
            let from = legacy.then_some(groups_before);
            if let Some(scope) = ctx
                .legacy
                .iter_mut()
                .find(|s| outer != 0 && s.outer == outer)
            {
                scope.literals.push((sid, env2));
                scope.from = scope.from.or(from);
            } else {
                ctx.legacy.push(LegacyScope {
                    outer,
                    from,
                    literals: vec![(sid, env2)],
                });
            }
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
            self.let_vertex(env, id);
            let x = self.store.vm(parent);
            let n = x.arcs.len();
            let ex = x.extra();
            if let Some(arc) = ex.let_arcs.iter_mut().find(|l| l.id == id) {
                arc.env = None;
                arc.via.push(via);
            } else {
                ex.let_arcs.push(crate::store::LetArc {
                    id,
                    at: n,
                    env: Some(env),
                    via: vec![via],
                });
            }
        }
    }

    /// Before v0.18, a struct embedding a definition stays open to its own fields: declare
    /// them in every group the embeddings brought in.
    pub(crate) fn allow_own_fields(&mut self, v: VertexId, sid: StructId, from: usize, env: EnvId) {
        let groups: Vec<_> = self.store.v(v).allowed()[from..]
            .iter()
            .map(|a| a.group)
            .collect();
        // Embedded definitions allow each other's fields (union, not intersection).
        for &g in &groups {
            for &h in &groups {
                if g != h {
                    self.copy_allowed(v, g, h);
                }
            }
        }
        let mut decls = self.prog.strukt(sid).decls.clone();
        // The files of a package form one struct: an embedding in one file allows the
        // fields of the others.
        if self.store.v(v).parent.is_none() {
            let files: Vec<_> = (self.store.v(v).conjuncts.iter())
                .filter_map(|c| match c.expr {
                    ConjExpr::Expr(e) => Some(e),
                    ConjExpr::Value(..) => None,
                })
                .collect();
            for e in files {
                if let Ir::Struct(s) = self.prog.ir(e)
                    && *s != sid
                {
                    decls.extend(self.prog.strukt(*s).decls.iter().cloned());
                }
            }
        }
        // A comprehension is an embedding too (Go's `hasEmbed`): the fields it yielded are
        // the struct's own, those it did not yield are not.
        let mut i = 0;
        while let Some(d) = decls.get(i) {
            if let Decl::Comprehension(c) = d {
                for expr in [Some(c.body), c.fallback].into_iter().flatten() {
                    let Ir::Struct(body) = *self.prog.ir(expr) else {
                        continue;
                    };
                    let yielded = (self.store.v(v).extra.as_ref())
                        .is_some_and(|e| e.structs.iter().any(|r| r.sid == body && r.comp != 0));
                    if yielded {
                        decls.extend(self.prog.strukt(body).decls.iter().cloned());
                    }
                }
            }
            i += 1;
        }
        for g in groups {
            for d in &decls {
                match d {
                    Decl::Field { label, value, .. } => {
                        self.declare_label(v, g, *label);
                        // The field's own value is declared in the embedded definition's
                        // group too, so its fields are allowed recursively.
                        let child = self.groups.child(g, *label);
                        if let Some(a) = self.store.arc(v, *label) {
                            for c in &mut self.store.vm(a).conjuncts {
                                if matches!(c.expr, ConjExpr::Expr(e) if e == *value)
                                    && c.env == env
                                    && c.close.group.is_none()
                                {
                                    c.close.group = child;
                                }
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
                    Decl::Embed(_) | Decl::Comprehension(_) => {}
                }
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
        let raw = self.parked(ctx, |s| s.eval_expr(key, env));
        // Go's `processDynamic`: a key that is no value yet, without an error (a lookup in
        // `attemptOnly` mode of a field its vertex may still declare), drops the field.
        if let (Value::Bottom(b), Some(n)) = (&raw, self.nil_lookup.take())
            && std::sync::Arc::ptr_eq(b, &n)
        {
            return;
        }
        let kv = self.concrete(&raw);
        // Go's dynamic field task (tasks.go): errors at the key.
        let kpos = self.prog.pos(key);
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
    pub(crate) fn apply_patterns(&mut self, v: VertexId) {
        let n = self.store.v(v).patterns().len();
        if n == 0 {
            return;
        }
        self.check_pattern_filters(v);
        let arcs = self.store.v(v).arcs.clone();
        for a in arcs {
            let label = self.store.v(a).label;
            if !label.is_regular() && label.as_index().is_none() {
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
    /// Reports a pattern filter that is not a valid constraint (`[=~"BAD)"]: _`) on `v`,
    /// whether or not a field matches it.
    fn check_pattern_filters(&mut self, v: VertexId) {
        let ps = self.store.v(v).patterns().to_vec();
        for p in ps {
            let filter = self.eval_expr(p.filter, p.env);
            let bounds = match filter {
                Value::Vertex(w) => {
                    let w = self.store.deref(w);
                    let cs = self.store.v(w).constraints().iter();
                    cs.map(|(c, _)| c.clone()).collect()
                }
                other => vec![other],
            };
            for b in bounds {
                if let Value::Bound(BoundOp::Match | BoundOp::NotMatch, re) = &b
                    && let Value::Str(re) = &**re
                    && let Err(msg) = self.regex(re)
                {
                    let pos = self.prog.pos(p.value);
                    self.add_err(v, Bottom::eval(msg).at(pos).arc());
                    return;
                }
            }
        }
    }

    pub(crate) fn pattern_matches(&mut self, v: VertexId, i: usize, label: Label) -> bool {
        let Some(p) = self.store.v(v).patterns().get(i).cloned() else {
            return false;
        };
        let filter = self.eval_expr(p.filter, p.env);
        // List elements match by index (`{[...], [int]: int}`).
        let name = match label.as_index() {
            Some(i) => Value::int(i64::from(i)),
            None => Value::str(&label.name(&self.int)),
        };
        self.value_admits(&filter, &name)
    }
}

impl Engine {
    /// Embeds again what embedding an own field added to it (`t: {c, c: c: g: 1}` gives `t.c`
    /// a `g`, which `t` embeds too), until nothing changes.
    pub(crate) fn reembed(&mut self, ctx: &mut NodeCtx) {
        // Each round adds only the conjuncts that appeared since the last one; a field that
        // keeps growing through its own embedding is a structural cycle, which unification
        // reports and stops (`Engine::copying`).
        loop {
            let mut changed = false;
            for k in 0..ctx.embeds.len() {
                let (path, n, close) = ctx.embeds[k].clone();
                // The embedding may have reset vertices on the way: look the field up again.
                let mut expanded = Vec::new();
                let Some(w) = self.field_at(ctx.v, &path, &mut expanded) else {
                    continue;
                };
                let all = self.store.v(w).conjuncts.clone();
                if all.len() <= n {
                    // Expanded only to look: leave them to be evaluated in their own turn.
                    for e in expanded {
                        self.reset(e);
                    }
                    continue;
                }
                ctx.embeds[k].1 = all.len();
                changed = true;
                let keep = self.keeps_closedness(w);
                for c in all.into_iter().skip(n) {
                    let c = self.drop_inherited(c, keep);
                    let close = self.combine_ctx(c.close, close);
                    self.add_conjunct(ctx, Conjunct { close, ..c });
                }
            }
            if !changed {
                return;
            }
            self.settle(ctx);
        }
    }

    /// The field at `path` below `v`. An unprocessed vertex on the way is expanded (and
    /// recorded in `expanded`) only when the arc is missing because the embedding reset it.
    fn field_at(
        &mut self,
        v: VertexId,
        path: &[crate::label::Label],
        expanded: &mut Vec<VertexId>,
    ) -> Option<VertexId> {
        let mut w = v;
        for &l in path {
            w = self.store.deref(w);
            w = match self.store.arc(w, l) {
                Some(a) => a,
                None if w != v && self.store.v(w).status == crate::store::Status::Unprocessed => {
                    expanded.push(w);
                    self.expand(w);
                    self.store.arc(self.store.deref(w), l)?
                }
                None => return None,
            };
        }
        Some(w)
    }

    /// The labels from `v` down to its descendant `w`, if `w` is one.
    pub(crate) fn path_below(&self, v: VertexId, w: VertexId) -> Option<Vec<crate::label::Label>> {
        let mut path = Vec::new();
        let mut cur = w;
        while cur != v {
            let x = self.store.v(cur);
            if x.is_disjunct {
                return None;
            }
            path.push(x.label);
            cur = x.parent?;
        }
        path.reverse();
        (!path.is_empty()).then_some(path)
    }
}
