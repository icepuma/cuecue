//! Workflows: tasks declared in a CUE value, run in dependency order (Go's `tools/flow`,
//! which `cue cmd` uses).
//!
//! A [`Controller`] finds the tasks below [`Config::root`] with a host-provided
//! [`TaskFunc`], derives their dependencies from the references between them, and runs
//! each task once the tasks it depends on are done, concurrently where they are
//! independent. A task's results are unified into the configuration, which is then
//! re-evaluated, so that later tasks see them (and new tasks may appear).
//!
//! Tasks do their work in two steps: [`Runner::start`] reads the task's inputs from the
//! configuration (on the controller's thread), and the returned [`Job`] does the work on a
//! thread of its own, returning the values to fill in as [`Data`].

mod cycle;
mod error;
mod events;
mod tasks;

use events::Msg;
pub use events::{Events, Host, Waker};

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use cuecue_eval::{HostExpr, Label};

pub use error::{Position, TaskContext, TaskError};

use crate::context::{Context, Value};
use crate::error::Error;

/// Options for interpreting a value as a workflow (Go's `flow.Config`).
#[allow(clippy::struct_excessive_bools)] // the options of Go's `flow.Config`
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Config {
    /// The path below which tasks are searched (`["command", name]` for `cue cmd`).
    pub root: Vec<String>,
    /// Tasks outside the root are run too if a task inside refers to them.
    pub infer_tasks: bool,
    /// References to values that are already concrete scalars are no dependencies.
    pub ignore_concrete: bool,
    /// Tasks may be declared in hidden fields.
    pub find_hidden_tasks: bool,
    /// Tasks waiting for a service are run too, rather than deferred (for a run loop forked
    /// to serve a request, whose inputs are filled).
    pub run_inferred_tasks: bool,
    /// The host called as the tasks' states change, and the waker that has the run loop
    /// call it.
    pub events: Option<Events>,
}

/// Values a task fills into the configuration (Go values for `convert.FromGoValue`).
#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    Null,
    Bool(bool),
    Int(i64),
    /// A number written as a CUE literal (`1.5`, `0x10`).
    Number(String),
    String(String),
    Bytes(Vec<u8>),
    List(Vec<Data>),
    /// Fields of a struct; they are filled in sorted by name, as Go sorts map keys.
    Struct(Vec<(String, Data)>),
    /// A disjunction of values (`10 | "10"`).
    Or(Vec<Data>),
}

impl Drop for Data {
    /// Drops nested data without recursing, so data nested as deep as Go accepts
    /// (Go's `maxNestingDepth`) cannot overflow the stack.
    fn drop(&mut self) {
        fn children(d: &mut Data) -> Vec<Data> {
            match d {
                Data::List(xs) | Data::Or(xs) => std::mem::take(xs),
                Data::Struct(fs) => std::mem::take(fs).into_iter().map(|(_, d)| d).collect(),
                _ => Vec::new(),
            }
        }
        let mut stack = children(self);
        while let Some(mut d) = stack.pop() {
            stack.append(&mut children(&mut d));
        }
    }
}

/// The work of a task, run on a thread of its own: the values to fill in, if any.
pub type Job = Box<dyn FnOnce() -> Result<Option<Data>, TaskError> + Send>;

/// Runs one task (Go's `flow.Runner`).
pub trait Runner {
    /// Reads the inputs of the task `task` and returns the work to do.
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError>;

    /// Whether the task is a service (Go's `flow.Service`): a task, such as a server, that
    /// produces values at run time. Tasks referring to a service do not wait for it; they
    /// are deferred until a forked run loop serves an event. Cycles through a service are
    /// no errors.
    fn is_service(&self) -> bool {
        false
    }
}

/// Decides which values are tasks (Go's `flow.TaskFunc`): a runner for `v` if it is a
/// task, `None` if it is not, an error if it is an ill-formed task.
pub trait TaskFunc {
    fn task(&mut self, ctx: &mut Context, v: Value) -> Result<Option<Box<dyn Runner>>, TaskError>;
}

/// The state of a task (Go's `flow.State`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Waiting,
    Ready,
    Running,
    Terminated,
}

struct Task {
    runner: Box<dyn Runner>,
    /// The labels from the configuration's root to the task.
    labels: Vec<Label>,
    v: Value,
    err: Option<TaskError>,
    state: State,
    /// The tasks this one depends on, in the order found.
    deps: Vec<usize>,
    dep_set: HashSet<usize>,
    /// The runner is a service.
    is_service: bool,
    /// The task waits for a service: it is not run by this run loop.
    deferred: bool,
    /// The services it refers to.
    runtime_deps: Vec<usize>,
}

/// What a node of the configuration belongs to (Go's `nodes` map values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    None,
    Task(usize),
    /// Being visited for dependencies (Go's `cycleMarker`).
    Cycle,
}

/// Runs the tasks of a workflow (Go's `flow.Controller`).
pub struct Controller {
    cfg: Config,
    is_task: Box<dyn TaskFunc>,
    /// The configuration without task results, and the results filled in so far.
    base: Value,
    fills: Vec<Value>,
    /// How many of `fills` the current configuration includes.
    filled: usize,
    /// The current configuration: `base` and `fills` unified.
    inst: Value,
    keys: HashMap<String, usize>,
    tasks: Vec<Task>,
    nodes: HashMap<cuecue_eval::VertexId, Slot>,
    errs: TaskError,
}

impl std::fmt::Debug for Controller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Controller")
            .field("tasks", &self.tasks.len())
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// A controller for the workflow in `root`, finding tasks with `f` (Go's `flow.New`).
    pub fn new(ctx: &mut Context, cfg: Config, root: Value, f: Box<dyn TaskFunc>) -> Controller {
        let mut c = Controller {
            cfg,
            is_task: f,
            base: root,
            fills: Vec::new(),
            filled: 0,
            inst: root,
            keys: HashMap::new(),
            tasks: Vec::new(),
            nodes: HashMap::new(),
            errs: TaskError::default(),
        };
        c.init_tasks(ctx);
        c
    }

    /// The current configuration, task results included.
    pub fn value(&self) -> Value {
        self.inst
    }

    /// Runs the tasks until all are done or one fails (Go's `Controller.Run`). On failure
    /// it returns without waiting for the tasks still running.
    pub fn run(&mut self, ctx: &mut Context) -> Result<(), Error> {
        self.run_loop(ctx);
        if self.errs.is_empty() {
            Ok(())
        } else {
            Err(ctx.task_error(&self.errs))
        }
    }

    fn add_err(&mut self, e: TaskError) {
        self.errs.append(e);
    }

    fn run_loop(&mut self, ctx: &mut Context) {
        let (tx, rx) = mpsc::channel::<Msg>();
        let _entered = self.cfg.events.as_ref().map(|e| e.waker.enter(tx.clone()));
        self.mark_ready(ctx);
        while self.errs.is_empty() {
            let mut waiting = false;
            let mut running = false;
            for i in 0..self.tasks.len() {
                if self.tasks[i].deferred {
                    continue;
                }
                match self.tasks[i].state {
                    State::Waiting => waiting = true,
                    State::Ready => {
                        self.tasks[i].state = State::Running;
                        let labels = self.tasks[i].labels.clone();
                        let Some(v) = self.lookup(ctx, &labels) else {
                            self.tasks[i].state = State::Terminated;
                            continue;
                        };
                        self.tasks[i].v = v;
                        running = true;
                        let tx = tx.clone();
                        match self.tasks[i].runner.start(ctx, v) {
                            Ok(job) => {
                                std::thread::spawn(move || {
                                    let _ = tx.send(Msg::Done(i, job()));
                                });
                            }
                            Err(e) => {
                                let _ = tx.send(Msg::Done(i, Err(e)));
                            }
                        }
                    }
                    State::Running => running = true,
                    State::Terminated => {}
                }
            }
            if !running {
                if waiting {
                    self.add_err(TaskError::new("deadlock"));
                }
                break;
            }
            let (i, res) = match rx.recv() {
                Ok(Msg::Done(i, res)) => (i, res),
                Ok(Msg::Wake) => {
                    self.update(ctx);
                    continue;
                }
                Err(_) => break,
            };
            self.tasks[i].state = State::Terminated;
            match res {
                Ok(data) => {
                    if let Some(d) = data
                        && let Err(e) = self.update_task_results(ctx, i, &d)
                    {
                        self.add_err(e);
                        return;
                    }
                }
                Err(e) => {
                    let path = ctx.error_path(self.tasks[i].v);
                    // Go's `taskFailed`: `errors.Promote(err, "task failed")`.
                    let e = if e.is_cue() {
                        e
                    } else {
                        e.wrapf(None, "task failed")
                    };
                    let e = e.with_path(path);
                    self.tasks[i].err = Some(e.clone());
                    self.add_err(e);
                    return;
                }
            }
            if self.update_value(ctx) {
                self.init_tasks(ctx);
            } else {
                let labels = self.tasks[i].labels.clone();
                if let Some(v) = self.lookup(ctx, &labels) {
                    self.tasks[i].v = v;
                }
            }
            self.mark_ready(ctx);
        }
    }

    /// Go's `markReady`: tasks whose dependencies are done become ready.
    fn mark_ready(&mut self, ctx: &mut Context) {
        for i in 0..self.tasks.len() {
            if self.tasks[i].state != State::Waiting {
                continue;
            }
            let ready = self.tasks[i]
                .deps
                .iter()
                .all(|&d| self.tasks[d].state == State::Terminated);
            if ready {
                self.tasks[i].state = State::Ready;
            }
        }
        if crate::DebugFlags::from_env().tools_flow {
            let g = self.mermaid_graph(ctx);
            eprint!("tools/flow task dependency graph:\n```mermaid\n{g}```\n");
        }
        self.update(ctx);
    }

    /// Calls the host, if any (Go's `UpdateFunc`).
    fn update(&self, ctx: &mut Context) {
        if let Some(e) = &self.cfg.events {
            e.host.clone().update(ctx, self);
        }
    }

    /// Whether a service task is ready to run or running (as Go's `StartBackgroundWhenReady`
    /// checks).
    pub fn services_busy(&self) -> bool {
        self.tasks
            .iter()
            .any(|t| t.is_service && matches!(t.state, State::Ready | State::Running))
    }

    /// Go's `mermaidGraph`: the tasks and their dependencies.
    fn mermaid_graph(&self, ctx: &mut Context) -> String {
        use std::fmt::Write as _;
        let mut w = String::from("graph TD\n");
        for (i, t) in self.tasks.iter().enumerate() {
            let path = ctx
                .path_string(t.v)
                .replace('#', "#35;")
                .replace('"', "#quot;");
            let state = match t.state {
                State::Waiting => "Waiting",
                State::Ready => "Ready",
                State::Running => "Running",
                State::Terminated => "Terminated",
            };
            let _ = writeln!(w, "  t{i}(\"{path} [{state}]\")");
            for d in &t.deps {
                let _ = writeln!(w, "  t{i}-->t{d}");
            }
        }
        w
    }

    /// The value at `labels` in the current configuration, if it exists.
    fn lookup(&self, ctx: &mut Context, labels: &[Label]) -> Option<Value> {
        let mut cur = self.inst.0;
        for &l in labels {
            cur = ctx.rt.lookup_label(cur, l)?;
        }
        Some(Value::new(cur))
    }

    /// Go's `updateTaskResults`: adds the results of task `i` to the configuration.
    fn update_task_results(
        &mut self,
        ctx: &mut Context,
        i: usize,
        d: &Data,
    ) -> Result<(), TaskError> {
        let x = data_expr(ctx, d, 0)?;
        let v = ctx.rt.host_fill(&self.tasks[i].labels, x);
        self.fills.push(Value::new(v));
        Ok(())
    }

    /// Go's `updateValue`: re-evaluates the configuration with the results so far.
    fn update_value(&mut self, ctx: &mut Context) -> bool {
        if self.filled == self.fills.len() {
            return false;
        }
        self.filled = self.fills.len();
        let mut vs = vec![self.base];
        vs.extend(self.fills.iter().copied());
        self.inst = ctx.unify(&vs);
        for i in 0..self.tasks.len() {
            if self.tasks[i].state == State::Terminated {
                let labels = self.tasks[i].labels.clone();
                if let Some(v) = self.lookup(ctx, &labels) {
                    self.tasks[i].v = v;
                }
            }
        }
        true
    }
}

/// Go's `Value.FillPath`: the configuration `task` is part of with `d` filled in at the
/// field `field` of `task` (as a forked run loop fills in the event it serves).
pub fn fill_task(
    ctx: &mut Context,
    task: Value,
    field: &str,
    d: &Data,
) -> Result<Value, TaskError> {
    let x = data_expr(ctx, d, 0)?;
    let mut labels = ctx.path_labels(task);
    labels.push(ctx.rt.string_label(field));
    let root = Value::new(ctx.rt.root_of(task.0));
    let v = Value::new(ctx.rt.host_fill(&labels, x));
    Ok(ctx.unify(&[root, v]))
}

/// The names of the fields from the configuration's root to `v`, as a [`Config::root`].
pub fn field_path(ctx: &Context, v: Value) -> Vec<String> {
    ctx.path_labels(v)
        .into_iter()
        .map(|l| ctx.rt.label_name(l))
        .collect()
}

/// Go's `convert.maxNestingDepth`: the deepest value a task may fill in.
const MAX_NESTING_DEPTH: usize = 10_000;

/// `d`, nested `depth` levels deep in a task's result, as a value (Go's `fromGoValue`).
fn data_expr(ctx: &mut Context, d: &Data, depth: usize) -> Result<HostExpr, TaskError> {
    if depth > MAX_NESTING_DEPTH {
        return Err(TaskError::new(format!(
            "unsupported Go value: exceeded max nesting depth of {MAX_NESTING_DEPTH}"
        )));
    }
    let rt = &mut ctx.rt;
    Ok(match d {
        Data::Null => rt.host_null(),
        Data::Bool(b) => rt.host_bool(*b),
        Data::Int(i) => rt.host_int(*i),
        Data::Number(n) => rt
            .host_number(n)
            .map_err(|e| TaskError::new(format!("invalid number {n}: {e}")))?,
        Data::String(s) => rt.host_string(s),
        Data::Bytes(b) => rt.host_bytes(b),
        Data::List(xs) => {
            let xs = xs
                .iter()
                .map(|x| cuecue_eval::grow_stack(|| data_expr(ctx, x, depth + 1)))
                .collect::<Result<Vec<_>, _>>()?;
            ctx.rt.host_list(&xs)
        }
        Data::Or(xs) => {
            let xs = xs
                .iter()
                .map(|x| data_expr(ctx, x, depth))
                .collect::<Result<Vec<_>, _>>()?;
            ctx.rt.host_or(&xs)
        }
        Data::Struct(fs) => {
            // Go sorts the keys of a map.
            let mut fs: Vec<&(String, Data)> = fs.iter().collect();
            fs.sort_by(|a, b| a.0.cmp(&b.0));
            let mut xs = Vec::with_capacity(fs.len());
            for (k, x) in fs {
                let x = cuecue_eval::grow_stack(|| data_expr(ctx, x, depth + 1))?;
                xs.push((k.as_str(), x));
            }
            ctx.rt.host_struct(&xs)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Data, data_expr};
    use crate::Context;

    #[test]
    fn task_data_nests_to_go_max_nesting_depth() {
        let nested = |n: usize| (0..n).fold(Data::Int(1), |d, _| Data::List(vec![d]));
        let mut ctx = Context::new();
        // Filled in as a value, not parsed: no parser nesting limit applies under the path.
        let x = data_expr(&mut ctx, &nested(10_000), 0).expect("deep enough");
        let path: Vec<_> = (0..100).map(|_| ctx.rt.string_label("a")).collect();
        let v = ctx.rt.host_fill(&path, x);
        let json = ctx.rt.export_json(v).expect("exports");
        assert_eq!(json.matches('[').count(), 10_000);
        let err = data_expr(&mut ctx, &nested(10_001), 0).expect_err("too deep");
        let msg = "unsupported Go value: exceeded max nesting depth of 10000";
        assert!(format!("{err:?}").contains(msg), "{err:?}");
    }
}
