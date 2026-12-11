//! Errors with CUE-compatible text.

use std::cmp::Ordering;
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
}

/// A list of errors, displayed like `cue` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub diagnostics: Vec<Diagnostic>,
}

impl Error {
    /// Whether every error is an incomplete-value error (`cue vet` without `-c` accepts
    /// those).
    pub fn is_incomplete(&self) -> bool {
        !self.diagnostics.is_empty() && self.diagnostics.iter().all(|d| d.incomplete)
    }

    pub(crate) fn msg(msg: impl Into<String>) -> Error {
        Error {
            diagnostics: vec![Diagnostic {
                path: String::new(),
                msg: msg.into(),
                positions: Vec::new(),
                primary: false,
                incomplete: false,
            }],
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

impl Error {
    /// Sorts the errors and removes duplicates, as `cue` does before printing them (Go's
    /// `errors.Sanitize`, `list.removeMultiples`): by own position (none first, then by
    /// file and offset), then by path; errors sharing both are ordered by their text, and
    /// those with equal text are kept once. Positions print relative to `cwd`; they are
    /// compared as the absolute paths Go compares.
    pub fn sanitize(&mut self, cwd: &Path) {
        if self.diagnostics.len() <= 1 {
            return;
        }
        let mut a: Vec<(Option<Pos>, Vec<String>, Diagnostic)> =
            std::mem::take(&mut self.diagnostics)
                .into_iter()
                .map(|d| {
                    let pos = d
                        .primary
                        .then(|| d.positions.first().and_then(|p| Pos::parse(p, cwd)))
                        .flatten();
                    (pos, path_elems(&d.path), d)
                })
                .collect();
        a.sort_by(|x, y| compare_pos(x.0.as_ref(), y.0.as_ref()).then_with(|| x.1.cmp(&y.1)));
        let mut i = 0;
        while i < a.len() {
            let mut j = i + 1;
            while j < a.len() && a[i].0 == a[j].0 && a[i].1 == a[j].1 {
                j += 1;
            }
            if j - i == 1 {
                self.diagnostics.push(a[i].2.clone());
            } else {
                let mut group: Vec<(String, &Diagnostic)> =
                    a[i..j].iter().map(|e| (e.2.text(), &e.2)).collect();
                group.sort_by(|x, y| x.0.cmp(&y.0));
                group.dedup_by(|x, y| x.0 == y.0);
                self.diagnostics
                    .extend(group.into_iter().map(|(_, d)| d.clone()));
            }
            i = j;
        }
    }
}

impl Diagnostic {
    /// The error without its positions (Go's `Error()`).
    fn text(&self) -> String {
        if self.path.is_empty() {
            self.msg.clone()
        } else {
            format!("{}: {}", self.path, self.msg)
        }
    }
}

/// A position as Go's `token.Pos.Compare` sees it: file name and offset (line and column
/// order the same as the offset within a file).
#[derive(Debug, PartialEq, Eq)]
struct Pos {
    file: PathBuf,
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
        Some(Pos { file, line, col })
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

/// Go's `comparePosWithNoPosFirst` over `token.Pos.Compare`: no position first, absolute
/// paths before relative ones, then by file name and offset.
fn compare_pos(a: Option<&Pos>, b: Option<&Pos>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(a), Some(b)) => b
            .file
            .is_absolute()
            .cmp(&a.file.is_absolute())
            .then_with(|| a.file.as_os_str().cmp(b.file.as_os_str()))
            .then_with(|| (a.line, a.col).cmp(&(b.line, b.col))),
    }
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
        let order: Vec<_> = e.diagnostics.iter().map(Diagnostic::text).collect();
        assert_eq!(
            order,
            [
                "c: conflicting values",
                "a: another",
                "a: incompatible list lengths",
                "b: invalid value",
                "y: other dir",
                "x: embedded",
            ]
        );
        assert_eq!(path_elems(r#"a."b.c".0"#), ["a", r#""b.c""#, "0"]);
        assert_eq!(path_elems(""), Vec::<String>::new());
    }
}
