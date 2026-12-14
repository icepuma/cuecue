//! Syntax diagnostics.

use crate::{FileId, Span};

/// A syntax error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: FileId,
    pub span: Span,
    pub message: String,
}
