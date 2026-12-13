//! Each fuzz input gets an independent evaluator and explicit host budgets.
use cuecue::{Context, Limits};

pub fn context() -> Context {
    let mut ctx = Context::new();
    ctx.set_limits(Limits {
        max_steps: 100_000,
        max_depth: 1_000,
        max_vertices: 100_000,
    });
    ctx
}
