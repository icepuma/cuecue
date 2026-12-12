//! The error type shared by all stdlib packages.

use std::borrow::Cow;
use std::fmt;

/// An error raised by a stdlib function. The message is the text `cue` prints after
/// `error in call to <pkg>.<Func>: ` (or after `does not satisfy <pkg>.<Validator>: `).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StdError {
    message: Cow<'static, str>,
}

impl StdError {
    pub fn new(message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for StdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StdError {}
