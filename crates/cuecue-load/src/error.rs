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
pub struct LoadError(pub String, pub Vec<ErrorPos>, pub ErrorKind);

/// What kind of failure a [`LoadError`] is, where callers tell them apart as Go does with
/// `errors.As`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    #[default]
    Other,
    /// A file's `@version` attribute is not allowed (Go's `langversion.Error`).
    LanguageVersion,
}

impl LoadError {
    pub fn new(msg: impl Into<String>) -> LoadError {
        LoadError(msg.into(), Vec::new(), ErrorKind::Other)
    }

    pub(crate) fn at(msg: impl Into<String>, pos: Option<ErrorPos>) -> LoadError {
        LoadError(msg.into(), pos.into_iter().collect(), ErrorKind::Other)
    }

    /// Several errors as one, rendered one after another like `cue` prints a list. `None`
    /// for none.
    pub(crate) fn join(errs: Vec<LoadError>) -> Option<LoadError> {
        let mut it = errs.into_iter();
        let mut out = it.next()?;
        for e in it {
            // Go's `errors.As` finds a kind in any error of the list.
            let kind = if out.2 == ErrorKind::Other {
                e.2
            } else {
                out.2
            };
            out = LoadError(format!("{out}\n{}", e.0), e.1, kind);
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

    pub fn kind(&self) -> ErrorKind {
        self.2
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

/// An OS error as Go prints it (`syscall.Errno.Error`: the C library's message starting
/// lowercase, `permission denied`), else the error's own text.
pub fn os_err(e: &std::io::Error) -> String {
    let s = e.to_string();
    let Some(code) = e.raw_os_error() else {
        return s;
    };
    let s = s.strip_suffix(&format!(" (os error {code})")).unwrap_or(&s);
    let mut cs = s.chars();
    cs.next()
        .map_or_else(String::new, |c| c.to_lowercase().chain(cs).collect())
}
