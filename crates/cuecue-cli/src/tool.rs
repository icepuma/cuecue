//! The tasks of `cue cmd` (Go's `pkg/tool/*` runners): host I/O behind
//! [`cuecue::flow::Runner`].

mod cli;
mod exec;
mod file;
pub(crate) use file::{glob_files, valid_pattern};
pub(crate) mod http;
mod os;

use cuecue::flow::{Runner, TaskError};

pub(crate) use file::{glob_files as glob, valid_pattern as valid_glob};

/// The runner for a task kind (`$id`), if there is one (Go's `task.Lookup`). `Serve` tasks
/// add their servers to `services`.
pub(crate) fn runner(kind: &str, services: &http::Shared) -> Option<Box<dyn Runner>> {
    Some(match kind {
        "tool/http.Serve" => Box::new(http::Serve(services.clone())),
        "tool/cli.Print" => Box::new(cli::Print),
        "tool/cli.Ask" => Box::new(cli::Ask),
        "tool/exec.Run" => Box::new(exec::Run),
        "tool/file.Read" => Box::new(file::Read),
        "tool/file.Append" => Box::new(file::Write { append: true }),
        "tool/file.Create" => Box::new(file::Write { append: false }),
        "tool/file.Symlink" => Box::new(file::Symlink),
        "tool/file.Glob" => Box::new(file::Glob),
        "tool/file.Mkdir" => Box::new(file::Mkdir),
        "tool/file.MkdirTemp" => Box::new(file::MkdirTemp),
        "tool/file.RemoveAll" => Box::new(file::RemoveAll),
        "tool/http.Do" => Box::new(http::Do),
        "tool/os.Getenv" => Box::new(os::Getenv),
        "tool/os.Environ" => Box::new(os::Environ),
        _ => return None,
    })
}

/// An OS error of operation `op` on `path`, as Go's `*fs.PathError` prints it.
fn path_err(op: &str, path: &str, e: &std::io::Error) -> TaskError {
    TaskError::new(format!("{op} {path}: {}", crate::os_err(e)))
}

/// Go's `strconv.Quote`.
pub(crate) fn go_quote(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
