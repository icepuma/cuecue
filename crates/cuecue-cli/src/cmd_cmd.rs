//! `cue cmd`: runs a workflow command declared in `_tool.cue` files (Go's
//! `cmd/cue/cmd/cmd.go` and `custom.go`).

use std::cell::Cell;
use std::rc::Rc;

use clap::Args;
use cuecue::flow::{self, Runner, TaskError};
use cuecue::{Context, Kind, Value};

use crate::input::{self, Env, LoadOpts};
use crate::{Fail, Result};

const COMMAND_SECTION: &str = "command";

/// The flags of `cue cmd`.
#[derive(Args, Debug, Default, Clone)]
pub(crate) struct CmdArgs {
    pub args: Vec<String>,
    #[arg(short = 't', long = "inject")]
    pub inject: Vec<String>,
    #[arg(short = 'T', long = "inject-vars", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub inject_vars: Option<bool>,
    #[arg(long = "language-version")]
    pub language_version: Option<String>,
}

pub(crate) fn run(a: &CmdArgs) -> Result<()> {
    let Some((name, inputs)) = a.args.split_first() else {
        return Err(Fail::new(
            "cmd must be run as one of its subcommands\nRun 'cue help cmd' for known subcommands.",
        ));
    };
    let env = Env::new()?;
    let tools = build_tools(&env, a, inputs)?;
    let Some((mut ctx, root)) = tools else {
        return Err(not_found("no commands defined"));
    };
    custom_command(&mut ctx, root, name)?;
    do_tasks(&mut ctx, root, name)
}

/// The error of a command that cannot be run, with `cue`'s hints.
fn not_found(msg: &str) -> Fail {
    Fail::new(format!(
        "{msg}\nEnsure custom commands are defined in a \"_tool.cue\" file.\nRun 'cue help cmd' to list available custom commands."
    ))
}

/// Go's `buildTools`: the package with its tool files, after checking the package
/// without them.
fn build_tools(env: &Env, a: &CmdArgs, args: &[String]) -> Result<Option<(Context, Value)>> {
    let opts = LoadOpts {
        build: cuecue::ArgOptions::default(),
        tags: &a.inject,
        // `-T` defaults to true for `cue cmd` (Go's `addInjectionFlags`).
        tag_vars: a.inject_vars.unwrap_or(true),
        proto: (&[], None),
        language_version: a.language_version.as_deref(),
        tools: true,
    };
    let (mut insts, mut ctx) = input::instances(env, args, &opts)?;
    let Some(first) = insts.first() else {
        return Ok(None);
    };
    // The tool files of all instances, once each, build on the package (Go's `ti`).
    let mut tool = first.clone();
    tool.files.clear();
    tool.data.clear();
    for i in &mut insts {
        for f in std::mem::take(&mut i.files) {
            if !f.path.ends_with("_tool.cue") {
                i.files.push(f);
            } else if !tool.files.iter().any(|t| t.path == f.path) {
                tool.files.push(f);
            }
        }
    }
    // Go's `buildToolInstances`: the instances without their tool files must be valid.
    let built = ctx.build_instances(insts, &cuecue::ArgOptions::default())?;
    let values: Vec<Value> = built.values.iter().map(|s| s.value).collect();
    for &v in &values {
        ctx.validate(v, false)?;
    }
    let root = match values.as_slice() {
        [] => return Ok(None),
        [v] => *v,
        vs => ctx.merge(vs),
    };
    let root = ctx.build_in(&tool, root)?;
    Ok(Some((ctx, root)))
}

/// A workflow command, as `cue help cmd` lists it.
pub(crate) struct Command {
    pub name: String,
    pub short: String,
    pub long: String,
    pub usage: String,
}

/// The workflow commands of the package named by `inputs`, sorted by name; none if it
/// cannot be built (Go's `addCustomCommands`, which ignores errors).
pub(crate) fn commands(inputs: &[String]) -> Vec<Command> {
    let Ok(env) = Env::new() else {
        return Vec::new();
    };
    let Ok(Some((mut ctx, root))) = build_tools(&env, &CmdArgs::default(), inputs) else {
        return Vec::new();
    };
    let Some(cmds) = ctx.lookup_field(root, COMMAND_SECTION) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, o) in ctx.struct_fields(cmds, false) {
        if custom_command(&mut ctx, root, &name).is_err() {
            continue;
        }
        let doc = ctx.first_doc(o);
        let mut lookup = |key: &str, def: String| {
            ctx.lookup_field(o, key)
                .and_then(|v| ctx.value_string(v).ok())
                .unwrap_or(def)
                .trim()
                .to_owned()
        };
        let (mut usage, mut short, mut long) = (String::new(), String::new(), String::new());
        if let Some(doc) = doc {
            let (s, txt) = split_line(&doc);
            short = lookup("short", s);
            let mut txt = txt;
            if let Some(rest) = txt.strip_prefix("Usage:") {
                let (u, t) = split_line(rest);
                usage = u;
                txt = t;
            }
            usage = lookup("usage", usage);
            usage = lookup("$usage", usage);
            long = lookup("long", txt);
        }
        if !usage.starts_with(&format!("{name} ")) {
            usage.clone_from(&name);
        }
        out.push(Command {
            short: lookup("$short", short),
            long: lookup("$long", long),
            usage,
            name,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Go's `splitLine`: the first line and the rest, trimmed.
fn split_line(s: &str) -> (String, String) {
    match s.split_once('\n') {
        Some((l, t)) => (l.trim().to_owned(), t.trim().to_owned()),
        None => (s.to_owned(), String::new()),
    }
}

/// Go's `customCommand`: the command must exist and be declared in a tool file.
fn custom_command(ctx: &mut Context, root: Value, name: &str) -> Result<()> {
    let cmds = ctx.lookup_field(root, COMMAND_SECTION);
    let found = cmds.and_then(|c| ctx.lookup_field(c, name));
    let Some(cmds) = cmds.filter(|_| found.is_some()) else {
        let path = if cmds.is_some() { "command: " } else { "" };
        return Err(not_found(&format!("{path}field not found: {name}")));
    };
    if !ctx
        .conjunct_files(cmds)
        .iter()
        .any(|f| f.ends_with("_tool.cue"))
    {
        return Err(not_found(&format!("could not find command {name:?}")));
    }
    Ok(())
}

/// Go's `doTasks`.
fn do_tasks(ctx: &mut Context, root: Value, name: &str) -> Result<()> {
    let mut cfg = flow::Config::default();
    cfg.root = vec![COMMAND_SECTION.to_owned(), name.to_owned()];
    cfg.infer_tasks = true;
    cfg.ignore_concrete = true;
    let did_work = Rc::new(Cell::new(false));
    let services = crate::tool::http::services();
    let f = Box::new(TaskFunc {
        did_work: did_work.clone(),
        services: services.clone(),
    });
    let mut c = flow::Controller::new(ctx, cfg, root, f);
    c.run(ctx)?;
    if crate::tool::http::running(&services) {
        let forked = || -> Box<dyn flow::TaskFunc> {
            Box::new(TaskFunc {
                did_work: Rc::new(Cell::new(false)),
                services: services.clone(),
            })
        };
        let config = c.value();
        crate::tool::http::serve(ctx, &services, config, &forked)
            .map_err(|e| Fail::from(ctx.task_error(&e)))?;
    }
    if !did_work.get() {
        let sel = |s: &str| {
            if is_identifier(s) {
                s.to_owned()
            } else {
                crate::tool::go_quote(s)
            }
        };
        let path = format!("{COMMAND_SECTION}.{}", sel(name));
        let mut err = TaskError::at(None, format!("{path}: no tasks found"));
        if let Some(v) = ctx
            .lookup_field(root, COMMAND_SECTION)
            .and_then(|c| ctx.lookup_field(c, name))
        {
            command_errors(ctx, v, &mut err);
        }
        return Err(ctx.task_error(&err).into());
    }
    Ok(())
}

fn is_identifier(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        && cs.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        && !s.starts_with('_')
        && !s.starts_with('#')
}

/// Go's `commandErrors`: the errors in `v` and its regular fields, incomplete ones too.
fn command_errors(ctx: &mut Context, v: Value, out: &mut TaskError) {
    if let Some(e) = ctx.value_err(v) {
        out.append(e);
    }
    for (_, f) in ctx.struct_fields(v, false) {
        command_errors(ctx, f, out);
    }
    for e in ctx.list_elements(v) {
        command_errors(ctx, e, out);
    }
}

/// Go's `task.Context.TaskFunc` with `cue cmd`'s `taskKey`.
struct TaskFunc {
    did_work: Rc<Cell<bool>>,
    /// The servers of `Serve` tasks.
    services: crate::tool::http::Shared,
}

impl flow::TaskFunc for TaskFunc {
    fn task(&mut self, ctx: &mut Context, v: Value) -> Result<Option<Box<dyn Runner>>, TaskError> {
        let Some(kind) = task_key(ctx, v)? else {
            return Ok(None);
        };
        self.did_work.set(true);
        let Some(runner) = crate::tool::runner(&kind, &self.services) else {
            let pos = ctx.pos(v);
            return Err(TaskError::at(
                pos,
                format!("runner of kind {} not found", crate::tool::go_quote(&kind)),
            ));
        };
        // Verify the task against its schema.
        let (pkg, name) = kind.split_once('.').unwrap_or((&kind, ""));
        if let Some(schema) = ctx.builtin(pkg, name) {
            let u = ctx.unify_at(v, schema);
            // Go checks `v.Err()`, which reports the errors of its fields too.
            if let Err(e) = ctx.validate(u, false) {
                return Err(TaskError::from_error(e));
            }
        }
        Ok(Some(runner))
    }
}

/// Go's `taskKey`: the kind of task `v` is, if it is a struct with a `$id` from a tool
/// package.
fn task_key(ctx: &mut Context, v: Value) -> Result<Option<String>, TaskError> {
    if ctx.path_string(v).is_empty() || ctx.kind(v) != Kind::STRUCT {
        return Ok(None);
    }
    let Some(id) = ctx.lookup_field(v, "$id") else {
        return Ok(None);
    };
    if !ctx.value_file(id).is_some_and(|f| f.starts_with("tool/")) {
        return Ok(None);
    }
    ctx.value_string(id).map(Some)
}
