//! Finding the tasks of a configuration and the dependencies between them (Go's
//! `tools/flow/tasks.go`).

use cuecue_eval::builtin::Registry;
use cuecue_eval::{Dependency, DependencyVisitor, Runtime, VertexId};

use super::{Controller, Slot, State, Task, TaskError};
use crate::context::{Context, Value};

impl Controller {
    /// Go's `initTasks`: (re)discovers the tasks of the current configuration and their
    /// dependencies; existing tasks keep their index.
    pub(super) fn init_tasks(&mut self, ctx: &mut Context) {
        self.nodes.clear();
        let mut v = Some(self.inst);
        for name in self.cfg.root.clone() {
            v = v.and_then(|v| ctx.lookup_field(v, &name));
        }
        let Some(v) = v else {
            let path = self.cfg.root.join(".");
            self.add_err(TaskError::at(None, format!("{path}: field not found")));
            return;
        };
        if let Some(e) = ctx.value_err(v) {
            self.add_err(e);
            return;
        }
        self.find_root_tasks(ctx, v);
        let mut i = 0;
        while i < self.tasks.len() {
            if self.tasks[i].state == State::Waiting {
                self.mark_task_dependencies(ctx, i);
            }
            i += 1;
        }
        if !self.cfg.run_inferred_tasks {
            self.defer_tasks();
        }
        let e = self.check_cycle(ctx);
        if !e.is_empty() {
            self.add_err(e);
        }
    }

    /// Go's `findRootTasks`.
    fn find_root_tasks(&mut self, ctx: &mut Context, v: Value) {
        if self.get_task(ctx, Slot::None, v) != Slot::None {
            return;
        }
        let fields = ctx.struct_fields(v, self.cfg.find_hidden_tasks);
        for (_, f) in fields {
            self.find_root_tasks(ctx, f);
        }
        for e in ctx.list_elements(v) {
            self.find_root_tasks(ctx, e);
        }
    }

    /// Go's `getTask`: the task `v` is or belongs to, creating it if `v` is a task.
    fn get_task(&mut self, ctx: &mut Context, scope: Slot, v: Value) -> Slot {
        let w = v.vertex(ctx.id);
        if let Some(&s) = self.nodes.get(&w) {
            return s;
        }
        let key = ctx.path_string(v);
        let mut t = self.keys.get(&key).copied();
        if t.is_none() {
            match self.is_task.task(ctx, v) {
                Ok(Some(runner)) => {
                    let index = self.tasks.len();
                    let is_service = runner.is_service();
                    self.tasks.push(Task {
                        is_service,
                        deferred: false,
                        runtime_deps: Vec::new(),
                        runner,
                        labels: ctx.rt.path_labels(w),
                        v,
                        err: None,
                        state: State::Waiting,
                        deps: Vec::new(),
                        dep_set: std::collections::HashSet::new(),
                    });
                    self.keys.insert(key, index);
                    t = Some(index);
                }
                Ok(None) => {}
                // Outside the root, tasks are only inferred: errors are ignored.
                Err(e) => {
                    if self.in_root(ctx, w) {
                        self.add_err(e);
                    }
                }
            }
        }
        let mut scope = scope;
        if let Some(t) = t {
            scope = Slot::Task(t);
            if self.tasks[t].state <= State::Ready {
                self.tasks[t].v = v;
            }
            self.tag_children(ctx, w, t);
        }
        self.nodes.insert(w, scope);
        t.map_or(Slot::None, Slot::Task)
    }

    fn tag_children(&mut self, ctx: &mut Context, n: VertexId, t: usize) {
        for a in ctx.rt.value_arcs(n) {
            self.nodes.insert(a, Slot::Task(t));
            self.tag_children(ctx, a, t);
        }
    }

    /// Whether `n` is below the root of the workflow.
    fn in_root(&self, ctx: &Context, n: VertexId) -> bool {
        let path = ctx.rt.path_labels(n);
        path.len() >= self.cfg.root.len()
            && self
                .cfg
                .root
                .iter()
                .zip(&path)
                .all(|(r, &l)| l.is_regular() && ctx.rt.label_name(l) == *r)
    }

    /// Go's `findImpliedTask`: the task the node of `d` belongs to, if any.
    fn find_implied_task(&mut self, ctx: &mut Context, d: Dependency) -> Slot {
        if d.import {
            return Slot::None;
        }
        let mut n = Some(d.node);
        while let Some(x) = n {
            if self.cfg.ignore_concrete && ctx.rt.is_concrete_scalar(x) {
                return Slot::None;
            }
            if let Some(&s) = self.nodes.get(&x) {
                return s;
            }
            if !self.cfg.infer_tasks {
                return Slot::None;
            }
            if !d.is_root {
                let s = self.get_task(ctx, Slot::None, ctx.id.value(x));
                if s != Slot::None {
                    return s;
                }
            }
            n = ctx.rt.parent(x);
        }
        Slot::None
    }

    /// Go's `markTaskDependencies`.
    fn mark_task_dependencies(&mut self, ctx: &mut Context, t: usize) {
        let n = self.tasks[t].v.vertex(ctx.id);
        // The visitor holds the runtime while the controller, which needs the whole
        // context, handles each dependency: lend it back for that.
        let mut rt = std::mem::replace(&mut ctx.rt, Runtime::new(Registry::default()));
        let mut cb = DepCb { c: self, ctx, t };
        rt.visit_dependencies(n, &mut cb);
        ctx.rt = rt;
    }

    fn on_dependency(&mut self, ctx: &mut Context, t: usize, d: Dependency) -> bool {
        match self.find_implied_task(ctx, d) {
            Slot::Task(dep) => {
                self.add_dep(t, dep);
                return false;
            }
            Slot::Cycle => return false,
            Slot::None => {}
        }
        // A reference to a value that is no task may refer to tasks in turn.
        if d.import || self.nodes.get(&d.node) == Some(&Slot::Cycle) {
            return false;
        }
        self.nodes.insert(d.node, Slot::Cycle);
        true
    }

    /// Go's `addDep`: a service is waited for only at run time, a deferred task not at all.
    fn add_dep(&mut self, t: usize, dep: usize) {
        if dep == t {
            return;
        }
        if self.tasks[dep].is_service {
            self.tasks[t].runtime_deps.push(dep);
            return;
        }
        if self.tasks[dep].deferred || !self.tasks[t].dep_set.insert(dep) {
            return;
        }
        self.tasks[t].deps.push(dep);
    }

    /// Defers the tasks that wait for a service, directly or through other deferred tasks,
    /// and lets services not wait for deferred tasks (Go's `initTasks`).
    fn defer_tasks(&mut self) {
        let mut changed = true;
        while changed {
            changed = false;
            for i in 0..self.tasks.len() {
                let t = &self.tasks[i];
                if t.deferred || t.is_service {
                    continue;
                }
                if !t.runtime_deps.is_empty() || t.deps.iter().any(|&d| self.tasks[d].deferred) {
                    self.tasks[i].deferred = true;
                    changed = true;
                }
            }
        }
        for i in 0..self.tasks.len() {
            if self.tasks[i].is_service {
                let deps = std::mem::take(&mut self.tasks[i].deps);
                self.tasks[i].deps = deps
                    .into_iter()
                    .filter(|&d| !self.tasks[d].deferred)
                    .collect();
            }
        }
    }
}

struct DepCb<'a> {
    c: &'a mut Controller,
    ctx: &'a mut Context,
    t: usize,
}

impl DependencyVisitor for DepCb<'_> {
    fn dependency(&mut self, rt: &mut Runtime, d: Dependency) -> bool {
        std::mem::swap(&mut self.ctx.rt, rt);
        let r = self.c.on_dependency(self.ctx, self.t, d);
        std::mem::swap(&mut self.ctx.rt, rt);
        r
    }

    fn recursed(&mut self, _: &mut Runtime, node: VertexId) {
        self.c.nodes.insert(node, Slot::None);
    }
}
