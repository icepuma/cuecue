//! `tool/exec` (Go's `pkg/tool/exec`).

use std::io::Write as _;
use std::process::{Command, Stdio};

use cuecue::flow::{Data, Job, Runner, TaskContext, TaskError};
use cuecue::{Context, Kind, Value};

use super::go_quote;

/// `exec.Run`: runs a command.
pub(super) struct Run;

/// A captured stream: whether it is filled in as bytes.
type Capture = Option<bool>;

impl Runner for Run {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let (args, dir, env) = command(ctx, task)?;
        let stdin = match stream(ctx, task, "stdin")? {
            None => None,
            Some(v) => {
                let pos = ctx.pos(v);
                Some(
                    ctx.value_bytes(v)
                        .map_err(|e| e.wrapf(pos, "invalid input"))?,
                )
            }
        };
        let stdout: Capture =
            stream(ctx, task, "stdout")?.map(|v| ctx.incomplete_kind(v) == Kind::BYTES);
        let stderr: Capture =
            stream(ctx, task, "stderr")?.map(|v| ctx.incomplete_kind(v) == Kind::BYTES);
        let must = ctx
            .lookup_field(task, "mustSucceed")
            .ok_or_else(|| TaskError::at(None, "undefined value"))?;
        let pos = ctx.pos(must);
        let must = ctx
            .value_bool(must)
            .map_err(|e| e.wrapf(pos, "invalid bool value"))?;
        Ok(Box::new(move || {
            run(
                &args,
                dir.as_deref(),
                env.as_deref(),
                stdin,
                stdout,
                stderr,
                must,
            )
        }))
    }
}

/// A stream field of the task, if it is configured: an absent or null field is not; an
/// error must not be ignored.
fn stream(ctx: &mut Context, task: Value, name: &str) -> Result<Option<Value>, TaskError> {
    let Some(c) = ctx.lookup_field(task, name) else {
        return Ok(None);
    };
    if ctx.is_null(c) {
        return Ok(None);
    }
    if let Some(e) = ctx.value_err(c) {
        return Err(e);
    }
    Ok(Some(c))
}

/// Go's `mkCommand`: the arguments, directory and environment of the command.
#[allow(clippy::type_complexity)]
fn command(
    ctx: &mut Context,
    task: Value,
) -> Result<(Vec<String>, Option<String>, Option<Vec<String>>), TaskError> {
    let mut tc = TaskContext::new(ctx, task);
    let v = tc.lookup("cmd");
    if let Some(e) = tc.err() {
        return Err(e);
    }
    let Some(v) = v else {
        return Err(TaskError::at(None, "empty command"));
    };
    let mut args = Vec::new();
    match ctx.kind(v) {
        Kind::STRING => {
            let s = ctx.value_string(v)?;
            args.extend(s.split_whitespace().map(str::to_owned));
        }
        Kind::LIST => {
            let elems = ctx.list_elements(v);
            if elems.is_empty() {
                return Err(TaskError::at(None, "empty command list"));
            }
            for e in elems {
                args.push(ctx.value_string(e)?);
            }
        }
        _ => {}
    }
    if args.first().is_none_or(String::is_empty) {
        return Err(TaskError::at(None, "empty command"));
    }
    let dir = match ctx.lookup_field(task, "dir") {
        Some(d) => Some(ctx.value_string(d)?),
        None => None,
    };
    let mut env: Vec<String> = Vec::new();
    if let Some(e) = ctx.lookup_field(task, "env") {
        for x in ctx.list_elements(e) {
            let x = ctx.default(x).unwrap_or(x);
            match ctx.value_string(x) {
                Ok(s) => env.push(s),
                Err(err) => {
                    let pos = ctx.pos(x);
                    let s = ctx.format(x);
                    return Err(err.wrapf(
                        pos,
                        &format!("invalid environment variable value {}", go_quote(&s)),
                    ));
                }
            }
        }
        for (name, x) in ctx.struct_fields(e, false) {
            let x = ctx.default(x).unwrap_or(x);
            let k = ctx.kind(x);
            let s = if k == Kind::STRING {
                ctx.value_string(x)?
            } else if k == Kind::INT || k == Kind::FLOAT {
                ctx.format(x)
            } else {
                let pos = ctx.pos(x);
                let s = ctx.format(x);
                return Err(TaskError::at(
                    pos,
                    format!("invalid environment variable value {}", go_quote(&s)),
                ));
            };
            env.push(format!("{name}={s}"));
        }
    }
    Ok((args, dir, (!env.is_empty()).then_some(env)))
}

/// Runs the command (Go's `execCmd.Run` after `mkCommand`).
fn run(
    args: &[String],
    dir: Option<&str>,
    env: Option<&[String]>,
    stdin: Option<Vec<u8>>,
    stdout: Capture,
    stderr: Capture,
    must: bool,
) -> Result<Option<Data>, TaskError> {
    let path = match look_path(&args[0]) {
        Ok(p) => p,
        Err(e) => {
            return finish(
                Some(e),
                false,
                Vec::new(),
                Vec::new(),
                stdout,
                stderr,
                must,
                args,
            );
        }
    };
    // Go's `os.StartProcess` checks the directory first.
    if let Some(d) = dir
        && let Err(e) = std::fs::metadata(d)
    {
        let e = format!("chdir {d}: {}", crate::os_err(&e));
        return finish(
            Some(e),
            false,
            Vec::new(),
            Vec::new(),
            stdout,
            stderr,
            must,
            args,
        );
    }
    let mut cmd = Command::new(&path);
    cmd.args(&args[1..]);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    if let Some(env) = env {
        cmd.env_clear();
        for kv in env {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            cmd.env(k, v);
        }
    }
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
    cmd.stdout(if stdout.is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
    cmd.stderr(if stderr.is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
    // Go's `exec.Cmd.Run` error: a failed start, or the exit status.
    let (err, is_exit, out, errout) = match cmd.spawn() {
        Err(e) => (
            Some(format!("fork/exec {path}: {}", crate::os_err(&e))),
            false,
            Vec::new(),
            Vec::new(),
        ),
        Ok(mut child) => {
            if let (Some(data), Some(mut w)) = (stdin, child.stdin.take()) {
                std::thread::spawn(move || {
                    let _ = w.write_all(&data);
                });
            }
            match child.wait_with_output() {
                Err(e) => (Some(crate::os_err(&e)), false, Vec::new(), Vec::new()),
                Ok(o) => {
                    let err = exit_err(o.status);
                    let is_exit = err.is_some();
                    (err, is_exit, o.stdout, o.stderr)
                }
            }
        }
    };
    finish(err, is_exit, out, errout, stdout, stderr, must, args)
}

/// The results of the command, or its error if it must succeed.
#[allow(clippy::too_many_arguments)]
fn finish(
    err: Option<String>,
    is_exit: bool,
    out: Vec<u8>,
    errout: Vec<u8>,
    stdout: Capture,
    stderr: Capture,
    must: bool,
    args: &[String],
) -> Result<Option<Data>, TaskError> {
    let mut fields = Vec::new();
    if let Some(bytes) = stdout {
        fields.push(("stdout".to_owned(), output(bytes, out)));
    }
    let mut errout = errout;
    if let Some(bytes) = stderr {
        // An error other than a non-zero exit status, such as a missing program, is
        // reported via stderr too.
        if let Some(e) = &err
            && !is_exit
        {
            errout.extend_from_slice(e.as_bytes());
        }
        fields.push(("stderr".to_owned(), output(bytes, errout.clone())));
    }
    fields.push(("success".to_owned(), Data::Bool(err.is_none())));
    let Some(mut err) = err.filter(|_| must) else {
        return Ok(Some(Data::Struct(fields)));
    };
    // The captured stderr is otherwise lost, hiding why the command failed.
    let msg = String::from_utf8_lossy(&errout);
    let msg = msg.trim_end();
    if is_exit && !msg.is_empty() {
        err = format!("{err}\n  {}", msg.replace('\n', "\n  "));
    }
    let doc = format!(
        "[{}]",
        args.iter()
            .map(|a| go_quote(a))
            .collect::<Vec<_>>()
            .join(" ")
    );
    Err(TaskError::new(format!("command {doc} failed: {err}")))
}

fn output(bytes: bool, b: Vec<u8>) -> Data {
    if bytes {
        Data::Bytes(b)
    } else {
        Data::String(String::from_utf8_lossy(&b).into_owned())
    }
}

/// Go's `*exec.ExitError` text for a failed exit status.
fn exit_err(s: std::process::ExitStatus) -> Option<String> {
    if s.success() {
        return None;
    }
    if let Some(c) = s.code() {
        return Some(format!("exit status {c}"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(sig) = s.signal() {
            return Some(format!("signal: {}", signal_name(sig)));
        }
    }
    Some(s.to_string())
}

/// Go's `syscall.Signal.String` for the common signals.
#[cfg(unix)]
fn signal_name(sig: i32) -> String {
    match sig {
        1 => "hangup".into(),
        2 => "interrupt".into(),
        3 => "quit".into(),
        6 => "abort trap".into(),
        9 => "killed".into(),
        13 => "broken pipe".into(),
        15 => "terminated".into(),
        n => format!("signal {n}"),
    }
}

/// Go's `exec.LookPath`: a program without a slash is looked up in this process's
/// `$PATH`, whatever environment the command is given.
fn look_path(bin: &str) -> Result<String, String> {
    if bin.contains('/') {
        return Ok(bin.to_owned());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let dir = if dir.as_os_str().is_empty() {
            std::path::PathBuf::from(".")
        } else {
            dir
        };
        let p = dir.join(bin);
        if is_executable(&p) {
            return Ok(p.to_string_lossy().into_owned());
        }
    }
    Err(format!(
        "exec: {}: executable file not found in $PATH",
        go_quote(bin)
    ))
}

#[cfg(unix)]
fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(p).is_ok_and(|m| !m.is_dir() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &std::path::Path) -> bool {
    p.is_file()
}
