//! Cycles between tasks (Go's `tools/flow/cycle.go`).

use std::fmt::Write as _;

use super::{Controller, TaskError};
use crate::context::Context;

struct Checker<'a> {
    deps: &'a [Vec<usize>],
    visited: Vec<bool>,
    stack: Vec<usize>,
    /// The tasks of each cycle found.
    cycles: Vec<Vec<usize>>,
}

impl Checker<'_> {
    fn is_cyclic(&mut self, i: usize) -> bool {
        if !self.visited[i] {
            self.visited[i] = true;
            self.stack.push(i);
            for &d in &self.deps[i] {
                if !self.visited[d] && self.is_cyclic(d) {
                    return true;
                } else if self.visited[d] {
                    self.cycles.push(self.stack.clone());
                    return true;
                }
            }
        }
        self.stack.pop();
        self.visited[i] = false;
        false
    }
}

impl Controller {
    /// Go's `checkCycle`: an error for the first cycle between tasks.
    pub(super) fn check_cycle(&self, ctx: &mut Context) -> TaskError {
        let deps: Vec<Vec<usize>> = self.tasks.iter().map(|t| t.deps.clone()).collect();
        let mut cc = Checker {
            deps: &deps,
            visited: vec![false; deps.len()],
            stack: Vec::new(),
            cycles: Vec::new(),
        };
        for i in 0..deps.len() {
            if cc.is_cyclic(i) {
                break;
            }
        }
        let mut err = TaskError::default();
        // A service may refer to tasks reading its run-time values (Go's `addCycleError`).
        for stack in cc.cycles {
            if stack.iter().any(|&t| self.tasks[t].is_service) {
                continue;
            }
            let paths: Vec<String> = stack
                .iter()
                .map(|&t| ctx.path_string(self.tasks[t].v))
                .collect();
            let positions: Vec<_> = stack
                .iter()
                .filter_map(|&t| ctx.pos(self.tasks[t].v))
                .collect();
            let mut msg = String::from("cyclic task dependency:");
            for p in &paths {
                let _ = write!(msg, "\n\ttask {p} refers to");
            }
            let _ = write!(msg, "\n\ttask {}", paths[0]);
            err.append(TaskError::at_all(&positions, msg));
        }
        err
    }
}
