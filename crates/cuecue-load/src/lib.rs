//! Loading CUE instances: files, packages in directories, `cue.mod` modules, imports, build
//! attributes, `@tag` injection and `@embed`, after Go's `cuelang.org/go/cue/load` (v0.18.0).
//!
//! All file access goes through [`FileSystem`], so the loader works the same on disk
//! ([`OsFs`]), in memory ([`MemFs`], tests and wasm) or in any host. Packages of dependency
//! modules come from a [`ModuleResolver`]; with the `registry` feature, `RegistryResolver`
//! implements it over `cuecue-registry`.
//!
//! ```
//! use cuecue_load::{LoadConfig, Loader, MemFs};
//!
//! let fs: MemFs = [
//!     ("cue.mod/module.cue", "module: \"mod.com\"\nlanguage: version: \"v0.18.0\"\n"),
//!     ("root.cue", "package app\nname: string @tag(name)\n"),
//!     ("x/x.cue", "@if(prod)\npackage app\nreplicas: 3\n"),
//! ]
//! .into_iter()
//! .map(|(p, s)| (p.to_owned(), s.to_owned()))
//! .collect();
//! let cfg = LoadConfig::new("x").with_tags(["name=web", "prod"]);
//! let insts = Loader::with_config(&fs, cfg).load(&[]).unwrap();
//! let paths: Vec<_> = insts[0].files.iter().map(|f| f.path.as_str()).collect();
//! assert_eq!(paths, ["root.cue", "x/x.cue"]); // ancestor files first
//! // `-t name=web` is an extra conjunct of `name` for the host to compile.
//! let inj = &insts[0].files[0].injections[0];
//! assert_eq!(inj.value, cuecue_load::Injected::Cue("\"web\"".into()));
//! assert_eq!(insts[0].language_version.as_deref(), Some("v0.18.0"));
//! ```
//!
//! Semantics follow `cue`: files starting with `.` or `_`, `_test.cue` and `_tool.cue` files
//! and files excluded by `@if` are skipped (and listed when nothing is left); a directory
//! without `:pkg` loads the package named like it, else its only package; same-package files
//! of ancestor directories up to the module root are included; imports resolve to
//! `cue.mod/{gen,pkg,usr}`, the main module, or dependency modules; error messages are `cue`'s.
//!
//! Syntax errors in selected files are not load errors: they stay in
//! [`File::parsed`](cuecue_syntax::ParseResult) for the host to report.

// CUE file extensions are case-sensitive, like in `cue`.
#![allow(clippy::case_sensitive_file_extension_comparisons)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::panic))]

mod args;
mod attr;
pub use attr::{AttrField, ParsedAttr, parse_attr};
mod cache;
mod config;
mod embed;
mod error;
mod filetype;
mod form;
mod fs;
mod instance;
mod loader;
mod modfile;
mod package;
mod path;
mod resolver;
mod tags;
mod walk;

pub use cache::ParseCache;
pub use config::{EmbedDecoder, LoadConfig, TagVar};
pub use error::{ErrorKind, ErrorPos, LoadError, os_err};
pub use filetype::FileKind;
pub use fs::{DirEntry, FileSystem, MemFs, OsFs};
pub use instance::{
    Content, DataFile, Dependencies, Embed, EmbedPattern, EmbedValue, File, ImportCause,
    ImportFailure, ImportFingerprints, Injected, Injection, Instance, Interpretation, SchemaTags,
};
pub use loader::{Loader, SkipReason, SkippedDir, is_builtin};
pub use modfile::{LATEST_LANGUAGE_VERSION, Module};
#[cfg(feature = "registry")]
pub use resolver::RegistryResolver;
pub use resolver::{AbsolutePackage, ModuleResolver, ResolvedPackage};

/// Check a CUE syntax tree for data-only inputs, without loading packages or
/// following imports. Each error includes its source byte offset.
pub fn validate_data(ast: &cuecue_syntax::Ast, src: &str) -> Vec<(String, u32)> {
    let mut errors = form::validate(ast, src, form::Form::Data);
    if let Some(package) = ast.file.package {
        errors.insert(
            0,
            (
                "references not allowed in data mode".into(),
                package.span.start,
            ),
        );
    }
    errors
}
