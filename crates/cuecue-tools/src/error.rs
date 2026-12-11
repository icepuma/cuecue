//! Errors of a rewrite, positioned in the file they concern (Go's `errors.Error`).

use std::fmt;

/// An error of a rewrite. `file` indexes the files the rewrite was given; `offset` is a byte
/// offset in that file's source. Either is `None` for an error without a position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub file: Option<usize>,
    pub offset: Option<u32>,
    pub msg: String,
}

impl Error {
    pub(crate) fn new(msg: impl Into<String>) -> Error {
        Error {
            file: None,
            offset: None,
            msg: msg.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Error {}
