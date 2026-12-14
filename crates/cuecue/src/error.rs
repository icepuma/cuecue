//! Errors with CUE-compatible text.

use std::fmt;
use std::path::{Component, Path, PathBuf};

/// One error: the path where it occurred, the message and source positions
/// (`./file.cue:line:col`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: String,
    pub msg: String,
    pub positions: Vec<String>,
    /// `positions[0]` is the error's own position (Go's `Error.Position()`); the others
    /// are its input positions. Without it the error has no position of its own
    /// (`token.NoPos`), which [`Error::sanitize`] sorts first.
    pub primary: bool,
    /// The value is not concrete or not complete yet (Go's incomplete errors) rather than
    /// wrong.
    pub incomplete: bool,
    /// Optional guidance for the host. CUE text output omits this field.
    pub help: Option<String>,
}

/// A secondary input location for a diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputNote<'a> {
    pub position: &'a str,
}

impl Diagnostic {
    /// Convert this diagnostic for a host that uses `codespan-reporting`.
    /// Resolve each displayed CUE filename to its ID in the host's source files.
    /// Use the same source versions that produced the error. CUE reports a
    /// start position, so each label covers one character or the end of file.
    /// Locations that cannot be resolved remain visible as notes.
    #[cfg(feature = "codespan-reporting")]
    pub fn to_codespan<'a, F: codespan_reporting::files::Files<'a>>(
        &self,
        files: &'a F,
        mut resolve: impl FnMut(&str) -> Option<F::FileId>,
    ) -> codespan_reporting::diagnostic::Diagnostic<F::FileId> {
        use codespan_reporting::diagnostic::{Diagnostic, Label};
        let mut report = Diagnostic::error().with_message(if self.path.is_empty() {
            self.msg.clone()
        } else {
            format!("{}: {}", self.path, self.msg)
        });
        let mut location = |position: &str| {
            let (prefix, col) = position.rsplit_once(':')?;
            let (name, line) = prefix.rsplit_once(':').unwrap_or(("", prefix));
            let id = resolve(name)?;
            let line = files
                .line_range(id, line.parse::<usize>().ok()?.checked_sub(1)?)
                .ok()?;
            let start = line
                .start
                .checked_add(col.parse::<usize>().ok()?.checked_sub(1)?)?;
            let source = files.source(id).ok()?;
            let text = source.as_ref();
            if start == line.end && start != text.len() {
                return None;
            }
            let width = text
                .get(start..line.end)?
                .chars()
                .next()
                .map_or(0, char::len_utf8);
            Some((id, start..start + width))
        };
        for (i, pos) in self.positions.iter().enumerate() {
            if let Some((id, range)) = location(pos) {
                report.labels.push(if self.primary && i == 0 {
                    Label::primary(id, range)
                } else {
                    Label::secondary(id, range)
                });
            } else {
                report.notes.push(pos.clone());
            }
        }
        report.notes.extend(self.help.iter().cloned());
        report
    }

    /// The location of the error itself, if present.
    pub fn primary_position(&self) -> Option<&str> {
        self.positions
            .first()
            .filter(|_| self.primary)
            .map(String::as_str)
    }

    /// The contributing input locations in CUE display order.
    pub fn notes(&self) -> impl Iterator<Item = InputNote<'_>> {
        self.positions
            .iter()
            .skip(usize::from(self.primary))
            .map(|position| InputNote { position })
    }
}

/// A list of errors, displayed like `cue` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub diagnostics: Vec<Diagnostic>,
}

impl Error {
    /// The first message and the number of additional errors, as in Go's
    /// `errors.list.Error`. Display the error to include paths and positions.
    pub fn summary(&self) -> String {
        match self.diagnostics.as_slice() {
            [] => "no errors".into(),
            [first] => first.msg.clone(),
            [first, rest @ ..] => format!("{} (and {} more errors)", first.msg, rest.len()),
        }
    }

    /// Whether every error is an incomplete-value error (`cue vet` without `-c` accepts
    /// those).
    pub fn is_incomplete(&self) -> bool {
        !self.diagnostics.is_empty() && self.diagnostics.iter().all(|d| d.incomplete)
    }

    pub(crate) fn msg(msg: impl Into<String>) -> Error {
        Self::messages(std::iter::once(msg.into()))
    }

    pub(crate) fn messages(messages: impl Iterator<Item = String>) -> Error {
        Error {
            diagnostics: messages
                .map(|msg| Diagnostic {
                    path: String::new(),
                    msg,
                    positions: Vec::new(),
                    primary: false,
                    help: None,
                    incomplete: false,
                })
                .collect(),
        }
    }
}

impl From<cuecue_load::LoadError> for Error {
    fn from(err: cuecue_load::LoadError) -> Self {
        Self {
            diagnostics: err
                .into_diagnostics()
                .map(|d| Diagnostic {
                    path: String::new(),
                    msg: d.0,
                    primary: !d.1.is_empty(),
                    positions: d.1.iter().map(ToString::to_string).collect(),
                    incomplete: false,
                    help: None,
                })
                .collect(),
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.path.is_empty() {
            write!(f, "{}: ", self.path)?;
        }
        f.write_str(&self.msg)?;
        if !self.positions.is_empty() {
            f.write_str(":")?;
            for p in &self.positions {
                write!(f, "\n    {p}")?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{d}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

/// Go's `Value.Subsume` error, including the `ErrInexact` marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubsumeError {
    pub error: Error,
    /// The comparison may be a false negative, for example for different patterns.
    pub inexact: bool,
}

impl SubsumeError {
    /// The first diagnostic, count of other errors and any inexact marker.
    pub fn summary(&self) -> String {
        let mut summary = self.error.summary();
        if self.inexact {
            summary.push_str(": inexact subsumption");
        }
        summary
    }
}

impl fmt::Display for SubsumeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Go's errors.Details unwraps lists into individual diagnostics.
        if self.inexact && self.error.diagnostics.len() == 1 {
            f.write_str(&self.summary())
        } else {
            self.error.fmt(f)
        }
    }
}

impl std::error::Error for SubsumeError {}

#[cfg(feature = "serde")]
impl serde::ser::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::msg(msg.to_string())
    }
}

#[cfg(feature = "serde")]
impl serde::de::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::msg(msg.to_string())
    }
}

impl Error {
    /// Sorts the errors and removes duplicates, as `cue` does before printing them (Go's
    /// `errors.Sanitize`, `list.removeMultiples`): by own position (none first, then by
    /// file and offset), then by path; errors sharing both are ordered by their text, and
    /// those with equal text are kept once. Positions print relative to `cwd`; they are
    /// compared as the absolute paths Go compares.
    pub fn sanitize(&mut self, cwd: &Path) {
        cuecue_eval::sanitize(
            &mut self.diagnostics,
            |d| {
                let pos = d
                    .primary
                    .then(|| d.positions.first().and_then(|p| Pos::parse(p, cwd)))
                    .flatten();
                (pos, path_elems(&d.path))
            },
            |d| &d.msg,
        );
    }
}

/// A position as Go's `token.Pos.Compare` sees it: file name and offset (line and column
/// order the same as the offset within a file).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Pos {
    relative: bool,
    file: std::ffi::OsString,
    line: u32,
    col: u32,
}

impl Pos {
    /// Parses `file:line:col`. Paths printed relative to the working directory (`./x`,
    /// `../x`) were absolute in Go; others (embedded files) were relative.
    fn parse(s: &str, cwd: &Path) -> Option<Pos> {
        let mut it = s.rsplitn(3, ':');
        let col = it.next()?.parse().ok()?;
        let line = it.next()?.parse().ok()?;
        let file = it.next()?;
        let file = if file.starts_with("./") || file.starts_with("../") {
            normalize(&cwd.join(file))
        } else {
            PathBuf::from(file)
        };
        Some(Pos {
            relative: !file.is_absolute(),
            file: file.into_os_string(),
            line,
            col,
        })
    }
}

/// `p` without `.` and `..` components (Go's `filepath.Clean`).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// The elements of a printed path (`a."b.c".0` → `a`, `"b.c"`, `0`), as Go's `Error.Path()`
/// holds them.
fn path_elems(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for c in path.chars() {
        if quoted {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                cur.push(c);
            }
            '.' => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() || !out.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(path: &str, msg: &str, positions: &[&str], primary: bool) -> Diagnostic {
        Diagnostic {
            path: path.into(),
            msg: msg.into(),
            positions: positions.iter().map(|p| (*p).to_owned()).collect(),
            primary,
            help: None,
            incomplete: false,
        }
    }

    #[test]
    fn sanitize_sorts_and_dedups_like_go() {
        let mut e = Error {
            diagnostics: vec![
                d("b", "invalid value", &["./t.cue:3:13", "./t.cue:3:4"], true),
                d("a", "incompatible list lengths", &["./t.cue:2:4"], true),
                d(
                    "c",
                    "conflicting values",
                    &["./t.cue:4:4", "./t.cue:4:15"],
                    false,
                ),
                d("a", "incompatible list lengths", &["./t.cue:2:4"], true),
                d("a", "another", &["./t.cue:2:4"], true),
                d("x", "embedded", &["schema.json:1:1"], true),
                d("y", "other dir", &["../up.cue:1:1"], true),
            ],
        };
        e.sanitize(Path::new("/w/dir"));
        let order: Vec<_> = e.diagnostics.iter().map(|d| (&*d.path, &*d.msg)).collect();
        assert_eq!(
            order,
            [
                ("c", "conflicting values"),
                ("a", "another"),
                ("a", "incompatible list lengths"),
                ("b", "invalid value"),
                ("y", "other dir"),
                ("x", "embedded"),
            ]
        );
        assert_eq!(path_elems(r#"a."b.c".0"#), ["a", r#""b.c""#, "0"]);
        assert_eq!(path_elems(""), Vec::<String>::new());
    }
}
