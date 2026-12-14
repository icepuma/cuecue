//! Lexer, parser and AST for CUE, pinned to the v0.18.0 Go implementation.
//!
//! ```
//! use cuecue_syntax::{parse_file, FileId, ExprKind};
//!
//! let src = "a: 1 + 2";
//! let res = parse_file(src, FileId(0));
//! assert!(res.diagnostics.is_empty());
//! let ast = &res.ast;
//! let cuecue_syntax::Decl::Field(field) = &ast[ast.file.decls][0] else { unreachable!() };
//! assert!(matches!(ast[field.value].kind, ExprKind::Binary { .. }));
//! ```
//!
//! # Design
//!
//! Built for speed:
//!
//! - The lexer ([`lexer`]) is zero-copy over `&str`. Tokens are a kind plus a `u32` byte span; no
//!   token allocates.
//! - The AST ([`ast`]) is index based. All expressions live in one arena (`Vec<Expr>`) addressed by
//!   [`ExprId`]; child lists (declarations, list elements, clauses, ...) are contiguous ranges
//!   ([`Slice`]) in per-type arenas. There is no `Box` per node, dropping is flat (no recursion
//!   even for 100k-long `a | b | ...` chains), and nodes are small.
//! - Identifiers are interned to [`Symbol`]s owned by the [`Ast`].
//! - Literal values are not decoded during parsing; the AST keeps spans and [`literal`] decodes
//!   strings, bytes and interpolation segments on demand.
//!
//! The parser is a port of `cuelang.org/go/cue/parser` (v0.18.0), including its error recovery,
//! language-version (`@version`) and `@experiment` handling, so that acceptance matches `cue`
//! exactly. It never panics; malformed input yields [`Diagnostic`]s and a best-effort AST.
//! Comments are grouped and attached to declarations (doc and trailing line comments) in a side
//! table; see [`Ast::comments`]. With [`ParseOptions::node_comments`] the parser also records Go's
//! own attachment of comments to every node ([`Ast::node_comments`]), which is what `cue fmt`
//! needs; it is opt-in because it slows parsing of commented files by about half.
//! [`RelPos`] recovers line breaks and blank lines before a node.
//!
//! `cue` always attaches the language version to the parse; [`ParseOptions::version`] plays the role
//! of the module's `language.version`. A file's own `@version(...)` attribute wins.

pub mod ast;
mod diagnostic;
pub mod go;
pub mod lexer;
pub mod literal;
pub mod module_path;
mod parser;
pub mod scope;
pub mod semver;
mod source;
pub mod version;

pub use ast::*;
pub use diagnostic::Diagnostic;
pub use parser::{
    DiagnosticOrigin, ParseOptions, ParseResult, Stop, parse_expr, parse_file,
    parse_file_bytes_with, parse_file_with,
};
pub use source::{FileId, LineCol, RelPos, SourceMap, Span};
