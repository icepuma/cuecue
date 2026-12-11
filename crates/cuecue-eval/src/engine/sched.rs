//! Go's task scheduler (`sched.go`, `scheduleConjunct` in `conjunct.go`): values and struct
//! literals go in at once; references, calls and operators become tasks that run in the order
//! they were scheduled, after the conjuncts before them are in. So `struct.MinFields(0) & ""`
//! meets `""` first, like Go.

use crate::engine::Engine;
use crate::engine::unify::NodeCtx;
use crate::ir::{ExprId, Ir, Pos};
use crate::store::{CloseCtx, EnvId, VertexId};

/// A scheduled conjunct. With each, the vertices being copied when it was met
/// (`Engine::copying`): like Go's `CycleInfo.Refs`, the chain travels with the conjunct, so a
/// cycle through copies is still seen when the task runs.
#[derive(Debug)]
pub(crate) enum Task {
    /// `handleResolver`: a resolved reference, unified in when run.
    Ref {
        w: VertexId,
        close: CloseCtx,
        pos: Pos,
        chain: Vec<VertexId>,
    },
    /// `handleExpr`: an operator, call or other evaluated expression.
    Expr {
        e: ExprId,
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
                close,
                pos,
                chain,
            } => {
                let outer = std::mem::replace(&mut self.copying, chain);
                self.add_vertex(ctx, w, close, pos);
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
        }
        true
    }
}
