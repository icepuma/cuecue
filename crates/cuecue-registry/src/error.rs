//! The crate's error type.

use cuecue_syntax::literal::go_quote;
use cuecue_syntax::module_path::VersionError;
use std::fmt;
use std::io;
use std::path::PathBuf;

/// Everything that can go wrong while configuring, fetching, caching or resolving modules.
///
/// Messages follow Go `cue`'s wording where there is one.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A file system operation failed.
    Io { path: PathBuf, source: io::Error },
    /// A module path, import path or file path is malformed.
    InvalidPath {
        kind: &'static str,
        path: String,
        reason: String,
    },
    /// A version is malformed or does not fit its module path.
    InvalidVersion { version: String, reason: String },
    /// A module path is known and the supplied version is invalid for that path.
    ModuleVersion(VersionError),
    /// `cue.mod/module.cue` (or a fetched module file) is invalid. `file` is empty for syntax
    /// and schema errors, which Go reports without the file name.
    ModFile { file: String, reason: String },
    /// `$CUE_REGISTRY`, a registry config file, or credentials configuration is invalid.
    Config(String),
    /// The module does not exist (or is not visible) in its registry.
    NotFound {
        module: String,
        host: Option<String>,
    },
    /// The registry answered with an error.
    Registry {
        module: String,
        host: String,
        status: u16,
        message: String,
    },
    /// The registry could not be reached.
    Network { host: String, message: String },
    /// Credentials could not be obtained or were rejected.
    Auth { host: String, message: String },
    /// Downloaded content does not match the digest or size its manifest promised.
    Digest {
        what: String,
        expected: String,
        actual: String,
    },
    /// A module zip is malformed or violates the module zip rules.
    Zip { module: String, reason: String },
    /// A module version's content is unusable, such as an invalid module file (Go's
    /// `module.ModuleError`).
    Module { module: String, reason: String },
    /// The operation needs the network, but the cache is offline.
    Offline { module: String },
    /// Dependency resolution failed (missing or ambiguous packages, conflicting requirements).
    Resolve(String),
    /// `check_tidy` found that `module.cue` would change.
    NotTidy { reason: Option<String> },
    /// Publishing or mirroring a module failed.
    Publish(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::InvalidPath { kind, path, reason } => {
                write!(f, "malformed {kind} path {}: {reason}", go_quote(path))
            }
            Error::InvalidVersion { version, reason } => {
                write!(f, "version {} invalid: {reason}", go_quote(version))
            }
            Error::ModuleVersion(e) => e.fmt(f),
            Error::ModFile { file, reason } if file.is_empty() => f.write_str(reason),
            Error::ModFile { file, reason } => write!(f, "invalid module file {file}: {reason}"),
            Error::Config(m) | Error::Resolve(m) | Error::Publish(m) => f.write_str(m),
            Error::NotFound { module, host: None } => write!(f, "module {module} not found"),
            Error::NotFound {
                module,
                host: Some(h),
            } => {
                write!(f, "module {module} in registry {h:?} not found")
            }
            // Go's `ModuleError`; an HTTP failure's message starts with its status.
            Error::Registry {
                module,
                host,
                message,
                ..
            } => write!(f, "module {module} in registry {host:?}: {message}"),
            Error::Network { host, message } => {
                write!(f, "cannot reach registry {host:?}: {message}")
            }
            Error::Auth { host, message } => {
                write!(f, "cannot authenticate to registry {host:?}: {message}")
            }
            Error::Digest {
                what,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "{what}: content mismatch: expected {expected}, got {actual}"
                )
            }
            Error::Zip { module, reason } => write!(f, "module {module}: invalid zip: {reason}"),
            Error::Module { module, reason } => write!(f, "module {module}: {reason}"),
            Error::Offline { module } => {
                write!(
                    f,
                    "module {module} is not in the cache and the registry is offline"
                )
            }
            Error::NotTidy { reason: None } => f.write_str("module is not tidy"),
            Error::NotTidy { reason: Some(r) } => write!(f, "module is not tidy: {r}"),
        }
    }
}

impl From<VersionError> for Error {
    fn from(error: VersionError) -> Self {
        match error {
            VersionError::Resolve(message) => Self::Resolve(message),
            VersionError::Path { path, reason } => Self::InvalidPath {
                kind: "module",
                path,
                reason,
            },
            e @ VersionError::InvalidVersion { .. } => Self::ModuleVersion(e),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::ModuleVersion(e) => Some(e),
            _ => None,
        }
    }
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    /// Whether this is a "module not found" error (Go's `modregistry.ErrNotFound`).
    pub fn is_not_found(&self) -> bool {
        matches!(self, Error::NotFound { .. })
    }
}

/// Short for `Result<T, Error>`.
pub type Result<T, E = Error> = std::result::Result<T, E>;
