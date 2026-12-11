//! Errors with CUE-compatible text.

use std::fmt;

/// One error: the path where it occurred, the message and source positions
/// (`./file.cue:line:col`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: String,
    pub msg: String,
    pub positions: Vec<String>,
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
