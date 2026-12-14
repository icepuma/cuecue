//! Text protocol buffers: a port of `github.com/protocolbuffers/txtpbfmt` (the version
//! `cue` v0.18.0 uses), whose parser, unquoting and pretty printer CUE's
//! `encoding/protobuf/textproto` builds on.
//!
//! [`parse`] turns textproto text into [`Node`]s that keep comments, with the meta comment
//! configuration (`# txtpbfmt: ...`) applied as txtpbfmt does: sorting, duplicate removal,
//! string wrapping. [`unquote`] reads a string or bytes field. [`pretty`] writes nodes the way
//! `parser.Pretty` does.
//!
//! What a textproto value means depends on a schema; the schema-driven decoder and encoder
//! live with the evaluator binding (`cuecue`).
//!
//! Gaps: message descriptors (`SortFieldsByFieldNumber`, field numbers) are not supported, as
//! `cue` never passes one; the txtpbfmt logger is not ported.

mod ast;
mod parse;
mod print;
mod sort;
mod wrap;

pub use ast::{Node, Position, Value, string_node};
pub use parse::{parse, unquote};
pub use print::pretty;
