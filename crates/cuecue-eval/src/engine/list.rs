//! List literals: elements, `...T` and length checks.

use crate::engine::Engine;
use crate::engine::unify::{NodeCtx, Pending};
use crate::error::Bottom;
use crate::ir::{ArcType, ExprId, Ir, ListElem};
use crate::label::Label;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};

impl Engine {
    pub(crate) fn add_list(&mut self, ctx: &mut NodeCtx, e: ExprId, env: EnvId, close: CloseCtx) {
        let Ir::List { elems, rest } = self.prog.ir(e).clone() else {
            return;
        };
        let pos = self.prog.pos(e);
        let v = ctx.v;
        let env2 = self.new_env(Some(env), v);
        // Go's `scheduleConjunct`: the kind is a list once the literal is scheduled, before
        // its elements are (`updateNodeType` ahead of `handleListLit`).
        self.mark_list(v, pos, Some(e), close.def.id);
        // Elements first, so an incomplete comprehension defers the whole literal.
        let mut items: Vec<Conjunct> = Vec::with_capacity(elems.len());
        for el in &elems {
            match el {
                ListElem::Expr(x) => items.push(Conjunct {
                    expr: ConjExpr::Expr(*x),
                    env: env2,
                    close,
                }),
                ListElem::Comprehension(c) => match self.yield_envs(c, env2) {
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
        ctx.progress += 1;
        let n = u32::try_from(items.len()).unwrap_or(u32::MAX);
        // Go's `processListLit`: a trailing `..._|_` limits the length like a list without an
        // ellipsis. Under the OpenLists experiment only that and a closed literal (`#[...]`)
        // limit it; other lists are open data, and a list in a definition or `close` is closed
        // by the check that closes structs, on its integer labels. Open data has no ellipsis
        // (`list_open`, Go's `AnyIndex`): it only has no fixed length.
        let by_bottom = matches!(rest, Some(Some(t)) if matches!(self.prog.ir(t), Ir::Bottom(_)));
        let rest = if by_bottom { None } else { rest };
        let open_lists = self.prog.open_lists.contains(&pos.file);
        let closed = by_bottom || !open_lists || self.prog.closed_lists.contains(&e);
        if open_lists && !close.group.is_none() {
            self.ensure_groups(v, close.group);
            if rest.is_some() {
                self.declare_open(v, close.group);
            }
            for i in 0..n {
                self.declare_label(v, close.group, Label::index(i));
            }
        }
        match rest {
            None if closed => self.set_list_len(v, n, pos, false),
            None => {}
            Some(t) => {
                self.store.vm(v).list_open = true;
                if let Some(t) = t {
                    let mut rc = close;
                    rc.set_optional();
                    let ex = self.store.vm(v).extra();
                    ex.list_rest.push((t, env2, rc));
                    ex.list_rest_start.push(n);
                }
            }
        }
        for (i, c) in items.into_iter().enumerate() {
            let label = Label::index(u32::try_from(i).unwrap_or(u32::MAX));
            let cc = self.child_ctx(c.close, label, u32::MAX);
            self.insert_field(
                v,
                label,
                ArcType::Member,
                Conjunct { close: cc, ..c },
                crate::store::GroupId::NONE,
            );
        }
    }

    /// Records the length of a closed list; conflicting lengths are an error, reported at
    /// `pos`, the list being added, or at the computed list (`computed`) involved.
    pub(crate) fn set_list_len(
        &mut self,
        v: VertexId,
        n: u32,
        pos: crate::ir::Pos,
        computed: bool,
    ) {
        let ex = self.store.vm(v).extra();
        if computed && ex.list_len_computed.is_none() {
            ex.list_len_computed = Some(pos);
        }
        match ex.list_len {
            Some(m) if m != n => {
                let pos = ex.list_len_computed.unwrap_or(pos);
                let (a, b) = (m.max(n), m.min(n));
                let b = Bottom::eval(format!("incompatible list lengths ({b} and {a})"));
                ex.list_len_err = true;
                // Go's `invalidListLength`: `ctx.Newf` at the current position.
                self.add_err(v, b.at(pos).primary().arc());
            }
            _ => ex.list_len = Some(n),
        }
    }

    /// Applies `...T` constraints to the elements they cover.
    pub(crate) fn apply_list_rest(&mut self, v: VertexId) {
        let Some(ex) = self.store.v(v).extra.as_ref() else {
            return;
        };
        if ex.list_rest.is_empty() {
            return;
        }
        let rest = ex.list_rest.clone();
        let starts = ex.list_rest_start.clone();
        let arcs = self.store.v(v).arcs.clone();
        for a in arcs {
            let Some(i) = self.store.v(a).label.as_index() else {
                continue;
            };
            for (k, &(t, env, close)) in rest.iter().enumerate() {
                if i >= starts.get(k).copied().unwrap_or(0) {
                    let label = self.store.v(a).label;
                    let cc = self.child_ctx(close, label, u32::MAX);
                    self.add_arc_conjunct(
                        a,
                        Conjunct {
                            expr: ConjExpr::Expr(t),
                            env,
                            close: cc,
                        },
                    );
                }
            }
        }
    }

    /// Elements beyond the length of a closed list are an error.
    pub(crate) fn check_list_len(&mut self, v: VertexId) {
        let vx = self.store.v(v);
        if !vx.is_list {
            return;
        }
        let Some(n) = vx.extra.as_ref().and_then(|e| e.list_len) else {
            return;
        };
        // The conflict has been reported where the lists met.
        if vx.extra.as_ref().is_some_and(|e| e.list_len_err) {
            return;
        }
        let max = vx
            .arcs
            .iter()
            .filter_map(|&a| self.store.v(a).label.as_index())
            .map(|i| i + 1)
            .max()
            .unwrap_or(0);
        if max > n {
            let b = Bottom::eval(format!("incompatible list lengths ({n} and {max})"));
            self.add_err(v, b.arc());
        }
    }
}
