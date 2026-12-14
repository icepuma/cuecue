//! The CUE evaluator: value model, compiler from syntax to IR, unification, disjunctions,
//! closedness, comprehensions, builtins and JSON export. Pure: no I/O.
//!
//! See `README.md` in this crate for the architecture and `BUILTINS.md` for adding builtin
//! packages.

// Evaluator code is dense with short-lived bindings (`v`, `w`, `a`, `e`) and wide dispatch
// matches; these pedantic lints fight that style without catching bugs.
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::match_same_arms,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::option_option,
    clippy::single_match_else
)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::panic))]

pub mod builtin;
mod compile;
mod engine;
mod error;
mod export;
mod go_sort;
pub use go_sort::sort as go_sort;
mod hash;
mod inspect;
mod ir;
mod kind;
mod label;
mod num;
mod runtime;
mod stats;
mod store;
mod validate;
pub use validate::ValidateOptions;
mod value;

pub use compile::{CompileError, Injection, SourceFile};
pub use cuecue_num::Int;
pub use engine::{Engine, FieldReads, Limits, SizeLimits, grow_stack};
pub use error::{Bottom, ErrCode, sanitize};
pub use export::{ExportError, Exported};
pub use inspect::trim::{Conjunct, ConjunctInfo, Src, SrcKind, ValueSource};
pub use inspect::{
    Attr, Clause, Constraint, Decl, Dependency, DependencyVisitor, Disjunction, Elem, Expr,
    FieldInfo, Hoisted, LinkTarget, Literal, Op, PatternLabel, PivotSession, Reference,
    ReferencePath, Selector, SelectorType, SubsumeOptions,
};
pub use ir::{PkgId, Pos};
pub use kind::{DefaultMode, Kind};
pub use label::Label;
pub use num::{Num, NumKind};
pub use runtime::{CancelToken, HostExpr, Imported, Runtime};
pub use stats::Stats;
pub use store::VertexId;
