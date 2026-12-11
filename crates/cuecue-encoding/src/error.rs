//! Decode and encode errors with CUE-compatible messages.

use std::fmt;

use cuecue_syntax::{FileId, Span};

/// How `cue` prints an error's location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    /// `message` followed by the span's `file:line:col` on its own line (JSON, TOML).
    Span,
    /// `file: message`: YAML errors without a line number.
    FileName,
    /// `file:line: message`: YAML errors carry only a line.
    FileLine(u32),
}

/// A decode or encode error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub file: FileId,
    /// Where the problem is. Always set for decode errors, best effort for YAML.
    pub span: Option<Span>,
    /// The message as `cue` prints it, without location.
    pub message: String,
    pub location: Location,
}

impl Error {
    pub(crate) fn at(file: FileId, offset: usize, message: impl Into<String>) -> Self {
        let o = u32::try_from(offset).unwrap_or(u32::MAX);
        Self {
            file,
            span: Some(Span::new(o, o)),
            message: message.into(),
            location: Location::Span,
        }
    }

    /// The first line `cue` prints for this error, given the file name it was decoded under.
    /// For [`Location::Span`] errors the position follows on its own line, rendered by the host.
    pub fn cue_message(&self, filename: &str) -> String {
        match self.location {
            Location::Span => self.message.clone(),
            Location::FileName => format!("{filename}: {}", self.message),
            Location::FileLine(line) => format!("{filename}:{line}: {}", self.message),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.location {
            Location::FileLine(line) => write!(f, "line {line}: {}", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Error {}
