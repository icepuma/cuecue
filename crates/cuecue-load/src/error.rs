//! Loading errors with `cue`'s message text and positions.

use std::borrow::Cow;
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

/// A loading failure. The first three fields are the first diagnostic's message,
/// positions and kind. Use [`LoadError::with_positions`] in place of the old tuple
/// constructor. A private list retains subsequent diagnostics in display order.
/// [`Display`](fmt::Display) renders all of them like `cue`:
///
/// ```text
/// import failed: cannot find package "mod.com/x": no files in package directory with package name "x":
///     ./root.cue:3:8
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError(pub String, pub Vec<ErrorPos>, pub ErrorKind, Vec<Self>);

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
        Self::with_positions(msg.into(), Vec::new(), ErrorKind::Other)
    }

    /// Construct a single diagnostic with its positions and error kind.
    pub fn with_positions(msg: String, positions: Vec<ErrorPos>, kind: ErrorKind) -> Self {
        Self(msg, positions, kind, Vec::new())
    }

    pub(crate) fn at(msg: impl Into<String>, pos: Option<ErrorPos>) -> LoadError {
        Self::with_positions(msg.into(), pos.into_iter().collect(), ErrorKind::Other)
    }

    /// Keep a flat list, even when individual files have several diagnostics.
    pub(crate) fn join(errs: Vec<LoadError>) -> Option<LoadError> {
        let mut it = errs.into_iter();
        let mut out = it.next()?;
        out.3.extend(it.flat_map(Self::into_diagnostics));
        Some(out)
    }

    /// Split a load failure into individual diagnostics in display order.
    pub fn into_diagnostics(mut self) -> impl Iterator<Item = Self> {
        let rest = std::mem::take(&mut self.3);
        std::iter::once(self).chain(rest)
    }

    /// The first diagnostic's message without positions.
    pub fn message(&self) -> &str {
        &self.0
    }

    /// The CLI message with earlier locations included, before the final
    /// position list. Use [`Self::into_diagnostics`] for structured errors.
    pub fn message_with_context(&self) -> Cow<'_, str> {
        if self.3.is_empty() {
            return Cow::Borrowed(self.message());
        }
        let mut text = String::new();
        // Writing to a String is infallible.
        let _ = self.write_to(&mut text, false);
        Cow::Owned(text)
    }

    /// The positions of the first diagnostic.
    pub fn positions(&self) -> &[ErrorPos] {
        &self.1
    }

    /// As in Go's `errors.As`, find the first specific kind in the list.
    pub fn kind(&self) -> ErrorKind {
        self.entries()
            .map(|e| e.2)
            .find(|&k| k != ErrorKind::Other)
            .unwrap_or_default()
    }

    fn entries(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.3)
    }

    pub(crate) fn messages_mut(&mut self) -> impl Iterator<Item = &mut String> {
        std::iter::once(&mut self.0).chain(self.3.iter_mut().map(|e| &mut e.0))
    }

    // Go places additional context positions after the entire error list.
    pub(crate) fn last_positions_mut(&mut self) -> &mut Vec<ErrorPos> {
        self.3.last_mut().map_or(&mut self.1, |e| &mut e.1)
    }

    fn write_to(&self, f: &mut impl fmt::Write, include_last_positions: bool) -> fmt::Result {
        for (i, e) in self.entries().enumerate() {
            if i != 0 {
                writeln!(f)?;
            }
            f.write_str(&e.0)?;
            if !e.1.is_empty() && (include_last_positions || i < self.3.len()) {
                f.write_str(":")?;
                for p in &e.1 {
                    write!(f, "\n    {p}")?;
                }
            }
        }
        Ok(())
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_to(f, true)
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

#[cfg(test)]
mod tests {
    use super::{ErrorKind, ErrorPos, LoadError};

    #[test]
    fn joins_keep_individual_kinds_and_positions() {
        let first = LoadError::new("first");
        let positions = |path: &str| ErrorPos {
            path: path.into(),
            line: 2,
            col: 3,
        };
        let second = LoadError::with_positions(
            "version".into(),
            vec![positions("v.cue")],
            ErrorKind::LanguageVersion,
        );
        let third = LoadError::with_positions(
            "conflict".into(),
            vec![positions("x.cue"), positions("y.cue")],
            ErrorKind::Other,
        );
        let nested = LoadError::join(vec![second.clone(), third.clone()]).unwrap();
        let all = LoadError::join(vec![first.clone(), nested]).unwrap();
        assert_eq!(all.kind(), ErrorKind::LanguageVersion);
        assert_eq!(
            all.message_with_context(),
            "first\nversion:\n    v.cue:2:3\nconflict"
        );
        assert_eq!(
            all.to_string(),
            "first\nversion:\n    v.cue:2:3\nconflict:\n    x.cue:2:3\n    y.cue:2:3"
        );
        assert_eq!(
            all.into_diagnostics().collect::<Vec<_>>(),
            [first, second, third]
        );
    }
}
