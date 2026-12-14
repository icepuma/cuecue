//! Source rewrites of CUE files, ported from Go's `cue/ast/astutil` and `tools/fix` (v0.18.0).
//!
//! Files are rewritten on the formatter's Go-shaped [`cuecue_format::Tree`]: a
//! [`SourceFile`] is a parsed file lowered to that tree, with the identifier resolution Go's
//! parser stores in `ast.Ident.Node` kept beside it ([`astutil::Refs`]). [`fix::instance`]
//! applies `cue fix`'s rewrites to the files of a package, and [`SourceFile::format`] prints
//! the result as `format.Node` does; [`astinternal::append_debug`] prints a tree as `cue exp ast
//! print` does.

// The ports keep Go's short names and function shapes so they can be diffed against the source.
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::struct_excessive_bools
)]

pub mod astinternal;
pub mod astutil;
pub mod diff;
mod error;
pub mod fix;
pub mod getgo;
mod go;
pub mod gotypes;
mod source;
mod text_edits;
pub mod trim;

pub use error::Error;
pub use source::SourceFile;
pub use text_edits::text_edits;
