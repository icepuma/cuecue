//! List literals: elements, `...T` and length checks.

use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::Bottom;
use crate::ir::{ArcType, ExprId, Ir, ListElem};
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, ListRest, VertexId};

impl Engine {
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
        let mut items: Vec<Conjunct> =
            Vec::with_capacity(elems.len().min(self.size_limits.max_list_len));
        for el in &elems {
            // A comprehension can yield no elements, even at the limit.
            if !matches!(el, ListElem::Comprehension(_))
                && let Err(b) = self.check_list_size(items.len() + 1)
            {
                self.add_err(v, b);
                return;
            }
            let waits = self.waits;
            let first_read = self.blocked_reads.len();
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
                ListElem::Comprehension(c) => match self
                    .parked(ctx, |s| s.yield_envs(c, env2, Some(items.len())))
                {
                    Ok((body, envs)) => {
                        if let Err(b) = self.check_list_size(items.len().saturating_add(envs.len()))
                        {
                            self.add_err(v, b);
                            return;
                        }
                        for en in envs {
                            items.push(Conjunct {
                                expr: ConjExpr::Expr(body),
                                env: en,
                                close,
                            });
                        }
                    }
                    Err(b) => {
                        // Go inserts each element before evaluating the next
                        // comprehension. Keep that prefix on a fatal error.
                        // A suspended literal will retry from the beginning.
                        let literal = Conjunct {
                            expr: ConjExpr::Expr(e),
                            env,
                            close,
                        };
                        if b.is_incomplete() {
                            // Go's processListLit keeps a returned error.
                            // Only a scheduler wait or a remaining producer
                            // can change the completed comprehension.
                            let failed = b.code == crate::error::ErrCode::Incomplete
                                && self.waits == waits
                                && self.blocked_reads.len() == first_read
                                && ctx.queue.is_empty()
                                && ctx.comps.is_empty()
                                && ctx.disjunctions.is_empty();
                            self.defer_failed(
                                ctx,
                                Pending::List {
                                    literal,
                                    prefix: items,
                                },
                                b,
                                failed,
                            );
                        } else {
                            if !items.is_empty() {
                                self.store.vm(v).is_list = true;
                                self.insert_list_items(v, items, close, pos);
                            }
                            self.defer(ctx, Pending::Conj(literal), b);
                        }
                        return;
                    }
                },
            }
        }
        // Only a completed literal supplies length and tail constraints.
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
        self.insert_list_items(v, items, close, pos);
        // Go inserts the elements before comparing lengths. Even an
        // incompatible list contributes constraints on existing elements.
        self.record_list_len(v, n, pos, rest.is_none() && closed, false);
    }

    pub(super) fn insert_list_items(
        &mut self,
        v: VertexId,
        items: Vec<Conjunct>,
        close: CloseCtx,
        pos: crate::ir::Pos,
    ) {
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
        if let Err(b) = self.check_list_size(n as usize) {
            self.add_err(v, b);
            return false;
        }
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
}
