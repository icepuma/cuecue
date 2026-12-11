//! Comprehensions: `for`, `if` and `let` clauses yielding environments for the body.

use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::{Bottom, EvalResult};
use crate::ir::{ArcType, Clause, Comprehension};
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};
use crate::value::Value;

impl Engine {
    /// Runs a struct comprehension, embedding the body once per yielded environment.
    pub(crate) fn run_comprehension(
        &mut self,
        ctx: &mut NodeCtx,
        comp: &Comprehension,
        env: EnvId,
        close: CloseCtx,
    ) {
        match self.yield_envs(comp, env) {
            Ok(envs) => {
                ctx.progress += 1;
                if envs.is_empty() {
                    // Yielding nothing still makes the enclosing literal a struct.
                    self.mark_struct(ctx.v, crate::ir::Pos::NONE, None);
                }
                self.next_comp += 1;
                let prev = std::mem::replace(&mut ctx.comp, self.next_comp);
                for e in envs {
                    self.add_expr(ctx, comp.body, e, close);
                }
                ctx.comp = prev;
            }
            Err(b) => {
                let p = Pending::Comp {
                    comp: Box::new(comp.clone()),
                    env,
                    close,
                };
                self.defer(ctx, p, b);
            }
        }
    }

    /// The environments a comprehension yields, in order.
    pub(crate) fn yield_envs(
        &mut self,
        comp: &Comprehension,
        env: EnvId,
    ) -> EvalResult<Vec<EnvId>> {
        let mut envs = vec![env];
        for cl in &comp.clauses {
            let mut next = Vec::new();
            for e in envs {
                match cl {
                    Clause::If(cond) => {
                        let v = self.eval_expr(*cond, e);
                        match self.concrete(&v) {
                            Value::Bool(true) => next.push(e),
                            Value::Bool(false) => {}
                            Value::Bottom(b) => return Err(b),
                            other => {
                                let s = self.fmt_value(&other);
                                let pos = self.prog.pos(*cond);
                                let b = if self.is_concrete_deep(&other) {
                                    Bottom::eval(format!("cannot use {s} as type bool"))
                                } else {
                                    Bottom::incomplete(format!(
                                        "incomplete condition {s} in if clause"
                                    ))
                                };
                                return Err(b.at(pos).arc());
                            }
                        }
                    }
                    Clause::Let { label, expr } => {
                        let b = self.binding_vertex();
                        let a = self.store.push_arc(b, *label);
                        let ax = self.store.vm(a);
                        ax.arc_type = ArcType::Member;
                        ax.conjuncts.push(Conjunct {
                            expr: ConjExpr::Expr(*expr),
                            env: e,
                            close: CloseCtx::default(),
                        });
                        next.push(self.new_env(Some(e), b));
                    }
                    Clause::For { key, value, src } => {
                        let pos = self.prog.pos(*src);
                        let sv = self.eval_expr(*src, e);
                        let sv = self.concrete(&sv);
                        let w = match sv {
                            Value::Vertex(w) => self.store.deref(w),
                            Value::Bottom(b) => return Err(b),
                            other => {
                                let s = self.fmt_value(&other);
                                let k = self.kind_of(&other);
                                let b = if self.is_concrete_deep(&other) {
                                    Bottom::eval(format!(
                                        "cannot range over {s} (found {}, want list or struct)",
                                        k.name()
                                    ))
                                } else {
                                    Bottom::incomplete(format!(
                                        "cannot range over {s} (incomplete type {})",
                                        k.name()
                                    ))
                                };
                                return Err(b.at(pos).arc());
                            }
                        };
                        let wx = self.store.v(w);
                        if !(wx.is_struct || wx.is_list) {
                            let s = self.fmt_value(&Value::Vertex(w));
                            return Err(Bottom::incomplete(format!("cannot range over {s}"))
                                .at(pos)
                                .arc());
                        }
                        let items = self.data_arcs(w);
                        for (l, a) in items {
                            let b = self.binding_vertex();
                            if let Some(k) = key {
                                let kv = match l.as_index() {
                                    Some(i) => Value::int(i64::from(i)),
                                    None => Value::str(&l.name(&self.int)),
                                };
                                self.bind(b, *k, kv);
                            }
                            let va = self.store.push_arc(b, *value);
                            self.store.vm(va).forward = Some(a);
                            self.store.vm(va).arc_type = ArcType::Member;
                            next.push(self.new_env(Some(e), b));
                        }
                    }
                }
            }
            envs = next;
        }
        Ok(envs)
    }

    fn binding_vertex(&mut self) -> VertexId {
        let b = self.store.new_vertex(Label::index(0), None);
        let bx = self.store.vm(b);
        bx.is_struct = true;
        bx.arc_type = ArcType::Member;
        bx.status = crate::store::Status::Final;
        b
    }

    fn bind(&mut self, b: VertexId, label: Label, v: Value) {
        let a = self.store.push_arc(b, label);
        let env = self.root_env();
        let ax = self.store.vm(a);
        ax.arc_type = ArcType::Member;
        ax.conjuncts.push(Conjunct {
            expr: ConjExpr::Value(v),
            env,
            close: CloseCtx::default(),
        });
    }
}
