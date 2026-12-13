//! List literals: elements, `...T` and length checks.

use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::Bottom;
use crate::ir::{ArcType, ExprId, Ir, ListElem};
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, ListRest, VertexId};

impl Engine {
    /// All typed ellipses constrain an element past the fixed prefix.
    pub(crate) fn list_tail_conjuncts(&self, v: VertexId) -> Vec<Conjunct> {
        self.store
            .v(v)
            .checks()
            .into_iter()
            .flat_map(|e| &e.list_rest)
            .filter_map(|r| {
                Some(Conjunct {
                    expr: self.literal_expr(r.value?),
                    env: r.env,
                    close: r.close,
                })
            })
            .collect()
    }

    pub(crate) fn add_list(&mut self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        let Ir::List {
            elems,
            rest,
            open_data,
        } = self.prog.ir(e).clone()
        else {
            return;
        };
        let pos = self.prog.pos(e);
        let v = ctx.v;
        let env2 = self.new_env(Some(env), v);
        // Elements first, so an incomplete comprehension defers the whole literal.
        let mut items: Vec<Conjunct> = Vec::with_capacity(elems.len());
        for el in &elems {
            match el {
                ListElem::Vertex(w) => items.push(Conjunct {
                    expr: ConjExpr::value(crate::value::Value::Vertex(*w)),
                    env: env2,
                    close,
                }),
                ListElem::Expr(x) => items.push(Conjunct {
                    expr: self.literal_expr(*x),
                    env: env2,
                    close,
                }),
                ListElem::Comprehension(c) => match self.parked(ctx, |s| s.yield_envs(c, env2)) {
                    Ok((body, envs)) => {
                        for en in envs {
                            items.push(Conjunct {
                                expr: ConjExpr::Expr(body),
                                env: en,
                                close,
                            });
                        }
                    }
                    Err(b) => {
                        let p = Pending::Conj(Conjunct {
                            expr: ConjExpr::Expr(e),
                            env,
                            close,
                        });
                        self.defer(ctx, p, b);
                        return;
                    }
                },
            }
        }
        // Only a completed literal supplies a list marker and its elements.
        self.store.vm(v).is_list = true;
        ctx.progress += 1;
        let n = u32::try_from(items.len()).unwrap_or(u32::MAX);
        // Go's `processListLit`: a trailing `..._|_` limits the length like a list without an
        // ellipsis. Under the OpenLists experiment only that and a closed literal (`#[...]`)
        // limit it; other lists are open data, and a list in a definition or `close` is closed
        // by the check that closes structs, on its integer labels. Open data has no ellipsis
        // (`list_open`, Go's `AnyIndex`): it only has no fixed length.
        let by_bottom = matches!(rest, Some(Some(t)) if matches!(self.prog.ir(t), Ir::Bottom(_)));
        let rest = if by_bottom { None } else { rest };
        let closed = by_bottom || !open_data;
        if !close.group.is_none() {
            if rest.is_some() {
                self.declare_open(v, close.group);
            } else if open_data && n == 0 {
                self.ensure_groups(v, close.group);
            }
        }
        if let Some(value) = rest {
            self.store.vm(v).list_open = true;
            let mut rc = close;
            rc.set_optional();
            let ex = self.store.vm(v).checks_mut();
            ex.list_rest.push(ListRest {
                start: n,
                preceding_patterns: ex.patterns.len(),
                value,
                env: env2,
                close: rc,
            });
        }
        for (i, c) in items.into_iter().enumerate() {
            let label = Label::index(u32::try_from(i).unwrap_or(u32::MAX));
            let cc = self.child_ctx(c.close, label, u32::MAX);
            self.insert_field(
                v,
                label,
                ArcType::Member,
                Conjunct { close: cc, ..c },
                close.group,
                pos,
            );
        }
        // Go inserts the elements before comparing lengths. Even an
        // incompatible list contributes constraints on existing elements.
        self.record_list_len(v, n, pos, rest.is_none() && closed, false);
    }

    /// Go processListLit and processListVertex compare each contribution at the
    /// position where it is inserted, before adding any incompatible elements.
    pub(crate) fn record_list_len(
        &mut self,
        v: VertexId,
        n: u32,
        pos: crate::ir::Pos,
        closed: bool,
        computed: bool,
    ) -> bool {
        let ex = self.store.vm(v).extra();
        let max = ex.max_list_len;
        if (n < max && closed) || (n > max && ex.list_len.is_some()) {
            let pos = ex.list_len_computed.unwrap_or(pos);
            let (lo, hi) = (n.min(max), n.max(max));
            let b = Bottom::eval(format!("incompatible list lengths ({lo} and {hi})"));
            self.add_err(v, b.at(pos).primary().arc());
            return false;
        }
        ex.max_list_len = max.max(n);
        if closed {
            ex.list_len = Some(n);
            if computed {
                ex.list_len_computed = Some(pos);
            }
        }
        true
    }

    /// Applies `...T` constraints to the elements they cover.
    pub(crate) fn apply_list_rest(&mut self, v: VertexId, old_arcs: usize, old_rest: usize) {
        let Some(ex) = self.store.v(v).checks() else {
            return;
        };
        if !ex.list_rest.iter().any(|r| r.value.is_some()) {
            return;
        }
        let rest = ex.list_rest.clone();
        let arcs = self.store.v(v).arcs.clone();
        for (index, a) in arcs.into_iter().enumerate() {
            let Some(i) = self.store.v(a).label.as_index() else {
                continue;
            };
            let start = if index < old_arcs { old_rest } else { 0 };
            for r in rest.iter().skip(start) {
                if i >= r.start
                    && let Some(t) = r.value
                {
                    let label = self.store.v(a).label;
                    let cc = self.child_ctx(r.close, label, u32::MAX);
                    self.add_arc_conjunct(
                        a,
                        Conjunct {
                            expr: self.literal_expr(t),
                            env: r.env,
                            close: cc,
                        },
                    );
                }
            }
        }
    }
}
