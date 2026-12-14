//! Copy the reachable graph. Publish each destination ID before following
//! edges, since parents, conjunct scopes and reference chains can lead back.

use super::Transfer;
use crate::grow_stack;
use crate::store::{
    ConjExpr, Conjunct, DisjKey, EnvId, Extra, INDEX_THRESHOLD, KindExpr, Pattern, PostCheck,
    RefId, Validation, VertexId,
};

impl Transfer<'_> {
    /// Check before descent and after growing either arena. A stop during
    /// transfer is permanent because some edges may already be incomplete.
    pub(super) fn stopped(&mut self) -> Option<VertexId> {
        if let Some(error) = self.dst.import_error {
            return Some(error);
        }
        let reason = self.dst.stop_reason()?;
        Some(self.stop_import(reason))
    }

    fn stop_import(&mut self, reason: &'static str) -> VertexId {
        let err = self.dst.stop(reason);
        let v = self
            .dst
            .store
            .new_vertex(crate::label::Label::index(0), None);
        let node = self.dst.store.vm(v);
        node.kind = crate::Kind::BOTTOM;
        node.status = crate::store::Status::Final;
        node.arc_type = crate::ir::ArcType::Member;
        node.err = Some(err);
        self.dst.import_error = Some(v);
        v
    }

    pub(crate) fn vertex(&mut self, id: VertexId) -> VertexId {
        if let Some(error) = self.stopped() {
            return error;
        }
        if let Some(&v) = self.vertices.get(&id) {
            return v;
        }
        let zero = self.src.store.zero == Some(id);
        if zero && let Some(v) = self.dst.store.zero {
            return v;
        }
        if self.dst.store.vertices.len() >= self.dst.limits.max_vertices {
            return self.stop_import(crate::engine::VERTEX_LIMIT);
        }
        if zero {
            return self.dst.store.zero_value();
        }
        grow_stack(|| self.copy_vertex(id))
    }

    fn copy_vertex(&mut self, id: VertexId) -> VertexId {
        let label = self.label(self.src.store.v(id).label);
        let v = self.dst.store.new_vertex(label, None);
        if let Some(error) = self.stopped() {
            return error;
        }
        let mut x = self.src.store.v(id).clone();
        x.label = label;
        self.vertices.insert(id, v);
        x.parent = x.parent.map(|p| self.vertex(p));
        for c in &mut x.conjuncts {
            if let Some(error) = self.stopped() {
                return error;
            }
            self.conjunct(c);
        }
        let indexed = x.arcs.len() > INDEX_THRESHOLD;
        for arc in &mut x.arcs {
            *arc = self.vertex(*arc);
            if let Some(error) = self.dst.import_error {
                return error;
            }
            if indexed {
                let label = self.dst.store.v(*arc).label;
                self.dst.store.arc_index.insert((v, label), *arc);
            }
        }
        x.scalar = x.scalar.map(|s| self.value(s));
        x.scalar_pos = self.pos(x.scalar_pos);
        x.err = x.err.map(|b| self.bottom(b));
        x.forward = x.forward.map(|f| self.vertex(f));
        x.kind_expr = match x.kind_expr {
            KindExpr::Range(e) => KindExpr::Range(self.expr(e)),
            KindExpr::Vertex(w) => KindExpr::Vertex(self.vertex(w)),
            KindExpr::Terms(w) => KindExpr::Terms(self.vertex(w)),
            k => k,
        };
        x.kind_pos = self.pos(x.kind_pos);
        for p in &mut x.pos {
            *p = self.pos(*p);
        }
        x.kind_def = self.def_id(x.kind_def);
        x.scalar_def = self.def_id(x.scalar_def);
        if x.comps().is_some() {
            let comps = x.comps_mut();
            for (expr, source) in &mut comps.active {
                *expr = self.expr(*expr);
                *source = source.map(|s| self.expr(s));
            }
            for (expr, w, path) in &mut comps.blocked {
                *expr = self.expr(*expr);
                *w = self.vertex(*w);
                for l in path {
                    *l = self.label(*l);
                }
            }
        }
        if let Some(ex) = &mut x.extra {
            self.extra(ex);
        }
        *self.dst.store.vm(v) = x;
        self.vertex_state(id, v);
        v
    }

    pub(crate) fn env(&mut self, id: EnvId) -> EnvId {
        if let Some(error) = self.stopped() {
            return *self
                .error_env
                .get_or_insert_with(|| self.dst.new_env(None, error));
        }
        if let Some(&env) = self.envs.get(&id) {
            return env;
        }
        grow_stack(|| {
            let mut env = *self.src.store.env(id);
            let dst = self.dst.store.new_env(env);
            if let Some(error) = self.stopped() {
                env.up = None;
                env.vertex = error;
                env.label = None;
                self.dst.store.envs[dst.0 as usize] = env;
                self.error_env = Some(dst);
                return dst;
            }
            self.envs.insert(id, dst);
            env.up = env.up.map(|up| self.env(up));
            env.vertex = self.vertex(env.vertex);
            env.label = env.label.map(|l| self.label(l));
            self.dst.store.envs[dst.0 as usize] = env;
            if let Some(chain) = self.src.env_chains.get(&id) {
                let mut frames = chain.to_vec();
                for f in &mut frames {
                    f.id = self.call_id(f.id);
                    f.call = self.expr(f.call);
                    f.head = self.func_type(f.head);
                    for t in &mut f.types {
                        *t = self.func_type(*t);
                    }
                }
                self.dst.env_chains.insert(dst, frames.into());
            }
            self.let_values(id, dst);
            dst
        })
    }

    pub(crate) fn ref_id(&mut self, id: RefId) -> RefId {
        if id == RefId(0) {
            return id;
        }
        if let Some(&r) = self.refs.get(&id) {
            return r;
        }
        grow_stack(|| {
            let mut node = self.src.refs[id.0 as usize];
            let dst = RefId(u32::try_from(self.dst.refs.len()).expect("reference table overflow"));
            self.dst.refs.push(node);
            self.refs.insert(id, dst);
            node.x = self.expr(node.x);
            node.arc = self.vertex(node.arc);
            node.node = self.vertex(node.node);
            node.next = self.ref_id(node.next);
            self.dst.refs[dst.0 as usize] = node;
            dst
        })
    }

    pub(crate) fn conjunct(&mut self, c: &mut Conjunct) {
        c.expr = match &c.expr {
            ConjExpr::Expr(e) => ConjExpr::Expr(self.expr(*e)),
            ConjExpr::Value(v, p) => ConjExpr::Value(self.value(v.clone()), self.pos(*p)),
        };
        c.env = self.env(c.env);
        c.close = self.close(c.close);
    }

    pub(crate) fn pattern(&mut self, p: &mut Pattern) {
        p.filter = self.expr(p.filter);
        p.value = self.expr(p.value);
        p.env = self.env(p.env);
        p.close = self.close(p.close);
    }

    pub(crate) fn disj_key(&mut self, key: DisjKey) -> DisjKey {
        match key {
            DisjKey::Expr(e, n) => DisjKey::Expr(self.expr(e), n),
            DisjKey::Value(v) => DisjKey::Value(self.vertex(v)),
        }
    }

    pub(crate) fn chain(&mut self, chain: &mut [VertexId]) {
        for v in chain {
            *v = self.vertex(*v);
        }
    }

    fn extra(&mut self, x: &mut Extra) {
        if let Some(checks) = &mut x.checks {
            self.validation(checks);
        }
        x.default_attempt = x.default_attempt.map(|v| self.vertex(v));
        self.chain(&mut x.scalar_waits);
        x.frozen_cycle = x.frozen_cycle.take().map(|b| self.bottom(b));
        x.temp_of = x.temp_of.map(|e| self.expr(e));
        x.wrapped = x.wrapped.map(|v| self.vertex(v));
        for (e, env, v, _) in &mut x.completed {
            *e = self.expr(*e);
            *env = self.env(*env);
            *v = self.vertex(*v);
        }
        x.pending_error = x.pending_error.take().map(|b| self.bottom(b));
        self.chain(&mut x.deferred_reads);
        self.chain(&mut x.receivers);
        if let Some((_, ctx)) = &mut x.scheduled {
            self.scheduler(ctx);
        }
        if let Some(ctx) = &mut x.deferred_tasks {
            self.scheduler(ctx);
        }
        x.blocked_err = x.blocked_err.take().map(|b| self.bottom(b));
        for a in &mut x.allowed {
            a.group = self.group(a.group);
            for l in &mut a.labels {
                *l = self.label(*l);
            }
        }
        for d in &mut x.disjuncts {
            d.value = self.value(d.value.clone());
        }
        for (key, _) in &mut x.choices {
            *key = self.disj_key(*key);
        }
        for r in &mut x.shared_refs {
            r.id = self.ref_id(r.id);
        }
        for key in &mut x.deferred {
            *key = self.disj_key(*key);
        }
        x.previous = x.previous.map(|v| self.vertex(v));
        for s in &mut x.structs {
            s.lit = self.expr(s.lit);
            s.sid = self.struct_id(s.sid);
            s.comp = self.comp_id(s.comp);
            s.env = self.env(s.env);
            for env in &mut s.repeat_envs {
                *env = self.env(*env);
            }
        }
        for l in &mut x.let_arcs {
            l.id = self.let_id(l.id);
            l.env = l.env.map(|env| self.env(env));
            for e in l.via.iter_mut().flatten() {
                *e = self.expr(*e);
            }
        }
        x.list_len_computed = x.list_len_computed.map(|p| self.pos(p));
        x.literal = x.literal.map(|e| self.expr(e));
        x.let_label = x.let_label.map(|l| self.label(l));
        x.child_err = x
            .child_err
            .take()
            .map(|(v, b)| (self.vertex(v), self.bottom(b)));
    }

    fn validation(&mut self, checks: &mut Validation) {
        for check in &mut checks.post_checks {
            match check {
                PostCheck::Comparison {
                    env,
                    expr,
                    cycle_refs,
                    chain,
                    ..
                } => {
                    *env = self.env(*env);
                    *expr = self.expr(*expr);
                    *cycle_refs = cycle_refs.map(|r| self.ref_id(r));
                    self.chain(chain);
                }
                PostCheck::Frozen { path, error } => {
                    for l in path {
                        *l = self.label(*l);
                    }
                    *error = self.bottom(error.clone());
                }
            }
        }
        for p in &mut checks.patterns {
            self.pattern(p);
        }
        for (a, b) in &mut checks.aliases {
            *a = self.group(*a);
            *b = self.group(*b);
        }
        for (v, p) in &mut checks.constraints {
            *v = self.value(v.clone());
            *p = self.pos(*p);
        }
        for r in &mut checks.list_rest {
            r.value = r.value.map(|e| self.expr(e));
            r.env = self.env(r.env);
            r.close = self.close(r.close);
        }
        for (v, err) in &mut checks.close_errs {
            *v = self.vertex(*v);
            *err = self.bottom(err.clone());
        }
        checks.kind_constraint = checks.kind_constraint.take().map(|v| self.value(v));
    }
}
