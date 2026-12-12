//! Go's task scheduler (`sched.go`, `scheduleConjunct` in `conjunct.go`): values and struct
//! literals go in at once; references, calls and operators become tasks that run in the order
//! they were scheduled, after the conjuncts before them are in. So `struct.MinFields(0) & ""`
//! meets `""` first, like Go.

use crate::engine::Engine;
use crate::engine::unify::NodeCtx;
use crate::ir::{ExprId, Ir, Pos, StructId};
use crate::store::{CloseCtx, EnvId, VertexId};

/// A scheduled conjunct. With each, the vertices being copied when it was met
/// (`Engine::copying`): like Go's `CycleInfo.Refs`, the chain travels with the conjunct, so a
/// cycle through copies is still seen when the task runs.
#[derive(Clone, Debug)]
pub(crate) enum Task {
    /// `handleResolver`: a resolved reference, unified in when run.
    Ref {
        w: VertexId,
        /// The reference.
        x: ExprId,
        close: CloseCtx,
        pos: Pos,
        chain: Vec<VertexId>,
        /// See [`Engine::open_inline`].
        open_inline: bool,
    },
    /// `handleExpr`: an operator, call or other evaluated expression.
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
            Ir::Call { func, args, .. } => !self.closes_literal(*func, args),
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

    /// Go's `closedLiteral`: a closing builtin applied to a struct literal closes the literal
    /// itself, scheduled at once.
    fn closes_literal(&self, func: ExprId, args: &[ExprId]) -> bool {
        let Ir::Builtin(f) = self.prog.ir(func) else {
            return false;
        };
        let closing = self
            .registry
            .func(*f)
            .is_some_and(|f| matches!(&*f.name, "close" | "__closeAll" | "__reclose"));
        match args {
            [a] if closing => match self.prog.ir(*a) {
                Ir::Struct(_) => true,
                Ir::Call { func, args, .. } => self.closes_literal(*func, args),
                _ => false,
            },
            _ => false,
        }
    }

    /// Runs the next scheduled task, if any: first come first served, so tasks it schedules
    /// queue behind the others.
    pub(crate) fn run_task(&mut self, ctx: &mut NodeCtx) -> bool {
        let Some(t) = ctx.queue.pop_front() else {
            return false;
        };
        match t {
            Task::Ref {
                w,
                x,
                close,
                pos,
                chain,
                open_inline,
            } => {
                let outer = std::mem::replace(&mut self.copying, chain);
                let saved = std::mem::replace(&mut self.open_inline, open_inline);
                self.add_resolved(ctx, w, x, close, pos);
                self.open_inline = saved;
                self.copying = outer;
            }
            Task::Expr {
                e,
                env,
                close,
                chain,
            } => {
                let outer = std::mem::replace(&mut self.copying, chain);
                self.eval_task(ctx, e, env, close);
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
        let r = f(self);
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
    pub(crate) fn run_unstarted(&mut self, p: VertexId) {
        let Some(i) = self.parked.iter().rposition(|c| c.v == p) else {
            return;
        };
        if self.parked[i].queue.is_empty() {
            return;
        }
        let mut ctx = std::mem::replace(&mut self.parked[i], NodeCtx::new(p));
        let outer = std::mem::replace(&mut self.attempt_only, true);
        while self.run_task(&mut ctx) {}
        self.attempt_only = outer;
        self.parked[i] = ctx;
    }
}
