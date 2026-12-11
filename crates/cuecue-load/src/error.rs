//! Loading errors with `cue`'s message text and positions.

use std::fmt;

/// A source position as `cue` prints it: the path relative to the loader's working directory
/// (`./x/a.cue`), with 1-based line and column.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ErrorPos {
    pub path: String,
    pub line: u32,
    pub col: u32,
}

impl fmt::Display for ErrorPos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.path, self.line, self.col)
    }
}

/// A loading failure. `.0` is the message as `cue` prints it (without positions) and `.1` the
/// positions it lists below the message. [`Display`](fmt::Display) renders both like `cue`:
///
/// ```text
/// import failed: cannot find package "mod.com/x": no files in package directory with package name "x":
///     ./root.cue:3:8
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError(pub String, pub Vec<ErrorPos>);

impl LoadError {
    pub fn new(msg: impl Into<String>) -> LoadError {
        LoadError(msg.into(), Vec::new())
    }

    pub(crate) fn at(msg: impl Into<String>, pos: Option<ErrorPos>) -> LoadError {
        LoadError(msg.into(), pos.into_iter().collect())
    }

    /// Several errors as one, rendered one after another like `cue` prints a list. `None`
    /// for none.
    pub(crate) fn join(errs: Vec<LoadError>) -> Option<LoadError> {
        let mut it = errs.into_iter();
        let mut out = it.next()?;
        for e in it {
            out = LoadError(format!("{out}\n{}", e.0), e.1);
        }
        Some(out)
    }

    /// The message without positions.
    pub fn message(&self) -> &str {
        &self.0
    }

    pub fn positions(&self) -> &[ErrorPos] {
        &self.1
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)?;
        if !self.1.is_empty() {
            f.write_str(":")?;
            for p in &self.1 {
                write!(f, "\n    {p}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for LoadError {}

/// An I/O error as Go's `syscall.Errno` reads: the OS message in lower case, without Rust's
/// ` (os error N)` suffix.
pub(crate) fn go_io_error(e: &std::io::Error) -> String {
    let s = e.to_string();
    let s = s.split(" (os error ").next().unwrap_or(&s);
    let mut c = s.chars();
    c.next()
        .map_or_default(|f| f.to_lowercase().chain(c).collect())
}
