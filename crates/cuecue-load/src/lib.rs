//! Loading CUE instances: files, packages in directories, `cue.mod` modules and imports.
//!
//! All file access goes through [`FileSystem`], so the loader works the same on disk
//! ([`OsFs`]), in memory ([`MemFs`], tests and wasm) or in any host.

// CUE file extensions are case-sensitive, like in `cue`.
#![allow(clippy::case_sensitive_file_extension_comparisons)]
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod fs;
mod load;

pub use fs::{DirEntry, FileSystem, MemFs, OsFs};
pub use load::{File, Instance, LoadError, Loader};
