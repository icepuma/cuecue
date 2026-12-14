//! Go's task scheduler (`sched.go`, `scheduleConjunct` in `conjunct.go`): values and struct
//! literals go in at once; references, calls and operators become tasks that run in the order
//! they were scheduled, after the conjuncts before them are in. So `struct.MinFields(0) & ""`
//! meets `""` first, like Go.

use super::closedness::Closing;
use crate::engine::Engine;
use crate::engine::unify::NodeCtx;
use crate::ir::{ExprId, Ir, Pos, StructId};
use crate::store::{CloseCtx, EnvId, VertexId};

/// A scheduled conjunct. With each, the vertices being copied when it was met
/// (`Engine::copying`): like Go's `CycleInfo.Refs`, the chain travels with the conjunct, so a
/// cycle through copies is still seen when the task runs.
#[derive(Clone, Debug)]
pub(crate) enum Task {
    Disjunctions,
    /// Go schedules pattern constraints alongside list literals.
    Pattern(crate::store::Pattern),
    /// Go's `handleListVertex` runs after previously scheduled literals.
    ListVertex(VertexId, CloseCtx),
    /// `handleListLit`, `handleResolver` or `handleExpr`, according to the expression kind.
    Expr {
        e: ExprId,
        env: EnvId,
        close: CloseCtx,
        chain: Vec<VertexId>,
    },
    /// `handleDynamic`: field `idx` of struct `sid`, a dynamic field, its key evaluated
    /// when run.
    Dynamic {
        sid: StructId,
        idx: usize,
        env: EnvId,
        close: CloseCtx,
        chain: Vec<VertexId>,
    },
}

impl Engine {
    /// Whether Go schedules `e` as a `handleExpr` task (`scheduleConjunct`'s `BinaryExpr`
    /// other than `&`, `Evaluator` and non-reference `Resolver` cases) instead of inserting it.
    pub(crate) fn is_task(&self, e: ExprId) -> bool {
        match self.prog.ir(e) {
            Ir::Call { .. } => self.closed_literal(e).is_none(),
            Ir::Interpolation { .. }
            | Ir::LabelRef { .. }
            | Ir::Outer { .. }
            | Ir::Slice { .. }
            | Ir::Unary { .. }
            | Ir::Bound { .. }
            // A `*Function` is an `Evaluator`, not a `Value`.
            | Ir::Func(_)
            | Ir::Binary { .. } => true,
            _ => false,
        }
    }

    /// Go's `closingBuiltin`: a closing builtin with one positional argument.
    pub(super) fn closing_call(&self, call: ExprId) -> Option<(&str, ExprId)> {
        let Ir::Call {
            func,
            args,
            labels,
            partial: false,
        } = self.prog.ir(call)
        else {
            return None;
        };
        let ([arg], Ir::Builtin(f)) = (args.as_slice(), self.prog.ir(*func)) else {
            return None;
        };
        let name = self.registry.func(*f)?.name.as_str();
        (matches!(name, "close" | "__closeAll" | "__reclose")
            && !labels.iter().any(Option::is_some))
        .then_some((name, *arg))
    }

    /// Go's `closedLiteral` schedules a struct directly. Only the nested calls
    /// produced by the explicitopen rewrite can share the literal's scope.
    pub(super) fn closed_literal(&self, call: ExprId) -> Option<(ExprId, Closing, bool)> {
        let (outer, arg) = self.closing_call(call)?;
        let (lit, closing, reclose) = match (outer, self.closing_call(arg)) {
            ("close", Some(("__reclose", lit))) | ("__reclose", Some(("close", lit))) => {
                (lit, Closing::Once, true)
            }
            ("close", Some(("__closeAll", lit))) => (lit, Closing::Recursively, false),
            ("close", None) => (arg, Closing::Once, false),
            ("__closeAll", None) => (arg, Closing::Recursively, false),
            ("__reclose", None) => (arg, Closing::No, true),
            _ => return None,
        };
        if !matches!(self.prog.ir(lit), Ir::Struct(_))
            || ((reclose || closing == Closing::Recursively)
                && !self.prog.explicit_open.contains(&self.prog.pos(lit).file))
        {
            return None;
        }
        Some((lit, closing, reclose))
    }

    /// Runs the next scheduled task, if any: first come first served, so tasks it schedules
    /// queue behind the others.
    pub(crate) fn run_task(&mut self, ctx: &mut NodeCtx, source: Pos) -> bool {
        let Some(t) = ctx.queue.pop_front() else {
            return false;
        };
        match t {
            Task::Disjunctions => ctx.disjunction_source = source,
            Task::Pattern(pattern) => {
                let group = pattern.close.group;
                let patterns = &mut self.store.vm(ctx.v).checks_mut().patterns;
                let i = u32::try_from(patterns.len()).unwrap_or(u32::MAX);
                patterns.push(pattern);
                if !group.is_none() {
                    self.declare_pattern(ctx.v, group, i);
                }
            }
            Task::ListVertex(w, close) => self.add_computed(ctx, w, close),
            Task::Expr {
                e,
                env,
                close,
                chain,
            } => {
                let outer = std::mem::replace(&mut self.copying, chain);
                if matches!(self.prog.ir(e), Ir::List { .. }) {
                    let outer = std::mem::replace(&mut self.cycle_refs, close.cycle_refs());
                    self.add_list(ctx, e, env, close);
                    self.cycle_refs = outer;
                } else if self.is_task(e) {
                    self.eval_task(ctx, e, env, close);
                } else {
                    self.resolve_task(ctx, e, env, close);
                }
                self.copying = outer;
            }
            Task::Dynamic {
                sid,
                idx,
                env,
                close,
                chain,
            } => {
                let outer = std::mem::replace(&mut self.copying, chain);
                self.add_dynamic(ctx, sid, idx, env, close);
                self.copying = outer;
            }
        }
        true
    }

    /// Runs `f`, an evaluation for a task of `ctx`'s vertex, with the vertex's state parked
    /// in the engine: Go's `nodeContext` is shared, not held by the task running, so a lookup
    /// in the vertex meanwhile can run the tasks it has not started (`run_unstarted`).
    pub(crate) fn parked<R>(&mut self, ctx: &mut NodeCtx, f: impl FnOnce(&mut Self) -> R) -> R {
        let v = ctx.v;
        self.parked.push(std::mem::replace(ctx, NodeCtx::new(v)));
        let r = self.with_reader(v, f);
        if let Some(c) = self.parked.pop() {
            *ctx = c;
        }
        r
    }

    /// Whether one of `p`'s tasks is evaluating, so that `p` may still declare arcs
    /// (Go's `mayDeclareArcs`: a task not done that does not complete only
    /// `allTasksCompleted`).
    pub(crate) fn task_running(&self, p: VertexId) -> bool {
        self.parked.iter().any(|c| c.v == p)
    }

    /// Go's `Vertex.lookup` driving its target forward: unless all its tasks were started
    /// (`allTasksStarted`), `p` runs them, in `attemptOnly` mode
    /// (`state.process(valueKnown|fieldConjunctsKnown, attemptOnly)`). Only a vertex one of
    /// whose tasks is evaluating has its tasks here; one expanding otherwise has its state
    /// in use.
    pub(crate) fn run_unstarted(&mut self, p: VertexId, source: Pos) {
        let Some(i) = self.parked.iter().rposition(|c| c.v == p) else {
            return;
        };
        if self.parked[i].queue.is_empty() {
            return;
        }
        let mut ctx = std::mem::replace(&mut self.parked[i], NodeCtx::new(p));
        let outer = std::mem::replace(&mut self.attempt_only, true);
        crate::engine::grow_stack(|| while self.run_task(&mut ctx, source) {});
        self.attempt_only = outer;
        self.parked[i] = ctx;
    }
}
