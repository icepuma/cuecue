//! Preserve suspended work without running tasks during a value import.

use super::{NodeCtx, Pending, Task};
use crate::engine::fields::FieldRead;
use crate::grow_stack;
use crate::runtime::transfer::Transfer;
use crate::store::{EnvId, VertexId};

impl Transfer<'_> {
    /// Index by environment once. Only copy bindings of reachable environments.
    pub(crate) fn index_lets(&mut self) {
        for (&(env, id), &v) in &self.src.let_memo {
            self.let_bindings.entry(env).or_default().push((id, v));
        }
    }

    pub(crate) fn let_values(&mut self, src: EnvId, dst: EnvId) {
        if let Some(bindings) = self.let_bindings.remove(&src) {
            for (id, v) in bindings {
                let key = (dst, self.let_id(id));
                let mapped = self.vertex(v);
                self.dst.let_memo.insert(key, mapped);
            }
        }
    }

    pub(crate) fn vertex_state(&mut self, id: VertexId, dst: VertexId) {
        if self.src.let_vertices.contains(&id) {
            self.dst.let_vertices.insert(dst);
        }
        if let Some(&(v, replaced)) = self.src.let_cache.get(&id) {
            let mapped = self.vertex(v);
            self.dst.let_cache.insert(dst, (mapped, replaced));
        }
        if let Some(&closing) = self.src.embed_closing.get(&id) {
            self.dst.embed_closing.insert(dst, closing);
        }
        if self
            .src
            .store
            .v(id)
            .extra
            .as_ref()
            .is_some_and(|x| x.call_part.is_some())
        {
            self.dst.call_parts = true;
        }
        if let Some(mut f) = self.src.frozen_fields.get(&id).cloned() {
            f.by = match f.by {
                FieldRead::Iteration(p) => FieldRead::Iteration(self.pos(p)),
                FieldRead::Reference(p) => FieldRead::Reference(self.pos(p)),
            };
            f.labels = f.labels.into_iter().map(|l| self.label(l)).collect();
            self.dst.frozen_fields.insert(dst, f);
        }
        if let Some(mut wait) = self.src.cycle_waits.get(&id).cloned() {
            for (v, l) in &mut wait.reads {
                *v = self.vertex(*v);
                *l = l.map(|l| self.label(l));
            }
            self.scheduler(&mut wait.ctx);
            self.dst.cycle_waits.insert(dst, wait);
        }
        if let Some(mut readers) = self.src.scalar_readers.get(&id).cloned() {
            for r in &mut readers {
                self.scheduler(r);
            }
            self.dst.scalar_readers.insert(dst, readers);
        }
        if let Some(checks) = self.src.default_checks.get(&id) {
            let checks = checks
                .iter()
                .map(|&(t, v)| (self.func_type(t), self.vertex(v)))
                .collect();
            self.dst.default_checks.insert(dst, checks);
        }
    }

    pub(crate) fn scheduler(&mut self, c: &mut NodeCtx) {
        c.v = self.vertex(c.v);
        for (p, err, _) in &mut c.pending {
            self.pending(p);
            *err = self.bottom(err.clone());
        }
        for (p, _) in &mut c.comps {
            self.pending(p);
        }
        for d in &mut c.disjunctions {
            d.key = self.disj_key(d.key);
            for (term, _) in &mut d.terms {
                self.conjunct(term);
            }
        }
        c.disjunction_source = self.pos(c.disjunction_source);
        for child in &mut c.waiting_scalars {
            grow_stack(|| self.scheduler(child));
        }
        for (v, p, _) in &mut c.operand_waits {
            *v = self.vertex(*v);
            *p = self.pos(*p);
        }
        for (child, p, _) in &mut c.waiting_disjunctions {
            grow_stack(|| self.scheduler(child));
            *p = self.pos(*p);
        }
        c.resolver = c.resolver.map(|(e, r)| (self.expr(e), self.ref_id(r)));
        c.expr_refs = self.ref_id(c.expr_refs);
        for (id, mut scope) in std::mem::take(&mut c.legacy) {
            for (group, embedding) in &mut scope.groups {
                *group = self.group(*group);
                *embedding = self.def_id(*embedding);
            }
            for (sid, env, embedding) in &mut scope.literals {
                *sid = self.struct_id(*sid);
                *env = self.env(*env);
                *embedding = self.def_id(*embedding);
            }
            c.legacy.insert(self.def_id(id), scope);
        }
        for (v, close) in &mut c.seen {
            *v = self.vertex(*v);
            *close = self.close(*close);
        }
        for (a, b) in &mut c.aliases {
            *a = self.group(*a);
            *b = self.group(*b);
        }
        c.comp = self.comp_id(c.comp);
        c.origin = c.origin.map(|e| self.expr(e));
        for (e, _) in &mut c.occurrences {
            *e = self.expr(*e);
        }
        c.share = c.share.map(|v| self.vertex(v));
        for (v, close, p, chain) in &mut c.shared {
            *v = self.vertex(*v);
            *close = self.close(*close);
            *p = self.pos(*p);
            self.chain(chain);
        }
        for t in c.queue.iter_mut().chain(&mut c.cyclic_calls) {
            self.task(t);
        }
        for (e, env, close, src, _) in &mut c.terms {
            *e = self.expr(*e);
            *env = self.env(*env);
            *close = self.close(*close);
            *src = self.expr(*src);
        }
        for (v, _, close, chain) in &mut c.embeds {
            *v = self.vertex(*v);
            *close = self.close(*close);
            self.chain(chain);
        }
        for (v, close, p) in c.cyclic_conjuncts.iter_mut().chain(&mut c.released) {
            *v = self.vertex(*v);
            *close = self.close(*close);
            *p = self.pos(*p);
        }
        c.stat.remap(self);
    }

    fn task(&mut self, t: &mut Task) {
        match t {
            Task::Disjunctions => {}
            Task::Pattern(p) => self.pattern(p),
            Task::ListVertex(v, close) => {
                *v = self.vertex(*v);
                *close = self.close(*close);
            }
            Task::Expr {
                e,
                env,
                close,
                chain,
            } => {
                *e = self.expr(*e);
                *env = self.env(*env);
                *close = self.close(*close);
                self.chain(chain);
            }
            Task::Dynamic {
                sid,
                env,
                close,
                chain,
                ..
            } => {
                *sid = self.struct_id(*sid);
                *env = self.env(*env);
                *close = self.close(*close);
                self.chain(chain);
            }
        }
    }

    fn pending(&mut self, p: &mut Pending) {
        match p {
            Pending::Conj(c) => self.conjunct(c),
            Pending::List { literal, prefix } => {
                self.conjunct(literal);
                for c in prefix {
                    self.conjunct(c);
                }
            }
            Pending::Operand {
                target,
                e,
                env,
                close,
            } => {
                *target = self.vertex(*target);
                *e = self.expr(*e);
                *env = self.env(*env);
                *close = self.close(*close);
            }
            Pending::Dynamic {
                sid, env, close, ..
            } => {
                *sid = self.struct_id(*sid);
                *env = self.env(*env);
                *close = self.close(*close);
            }
            Pending::Comp { comp, env, close } => {
                self.comprehension(comp);
                *env = self.env(*env);
                *close = self.close(*close);
            }
        }
    }
}
