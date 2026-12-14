//! `tool/cli` (Go's `pkg/tool/cli`).

use std::io::{Read as _, Write as _};

use cuecue::flow::{Data, Job, Runner, TaskContext, TaskError};
use cuecue::{Context, Kind, Value};

/// `cli.Print`: prints `text` and a newline to stdout.
pub(super) struct Print;

impl Runner for Print {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let text = tc.string("text");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        Ok(Box::new(move || {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{text}");
            let _ = out.flush();
            Ok(None)
        }))
    }
}

/// `cli.Ask`: prints `prompt` and reads one line from stdin as `response`.
pub(super) struct Ask;

impl Runner for Ask {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let prompt = tc.string("prompt");
        let response = tc.lookup("response");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        let kind = response.map_or(Kind::BOTTOM, |r| ctx.incomplete_kind(r));
        Ok(Box::new(move || {
            if !prompt.is_empty() {
                let mut out = std::io::stdout().lock();
                let _ = write!(out, "{prompt} ");
                let _ = out.flush();
            }
            // One byte at a time, so that no input past the newline is consumed: stdin may
            // be shared with later tasks.
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            let mut stdin = std::io::stdin().lock();
            loop {
                match stdin.read(&mut b) {
                    Ok(0) => break,
                    Ok(_) if b[0] == b'\n' => break,
                    Ok(_) => line.push(b[0]),
                    Err(e) => return Err(TaskError::new(crate::os_err(&e))),
                }
            }
            let s = String::from_utf8_lossy(&line);
            let s = s.strip_suffix('\r').unwrap_or(&s).to_owned();
            let v = if kind == Kind::BOOL {
                Data::Bool(s.to_lowercase() == "yes")
            } else {
                Data::String(s)
            };
            Ok(Some(Data::Struct(vec![("response".into(), v)])))
        }))
    }
}
