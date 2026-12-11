//! Embedding API: load CUE instances, evaluate them and export JSON.
//!
//! ```
//! let mut ctx = cuecue::Context::new();
//! let v = ctx.compile_str("in.cue", "a: 1\nb: a + 1").unwrap();
//! assert_eq!(ctx.export_json(v).unwrap(), r#"{"a":1,"b":2}"#);
//! ```

mod args;
mod context;
mod data;
mod error;
pub mod flow;
mod inspect;
mod jsonpb;
mod print;

pub use args::{ArgOptions, Built, Selected};
pub use context::{Context, DataOptions, Value};
pub use cuecue_eval::builtin::Registry;
pub use cuecue_eval::{
    Attr, Clause, Constraint, Decl, Elem, Exported, Expr, Hoisted, Int, Kind, Literal, Num,
    NumKind, Op, Reference,
};
pub use cuecue_load::{
    Dependencies, EmbedDecoder, FileSystem, Instance, LoadConfig, LoadError, Loader, MemFs,
    ModuleResolver, OsFs, ParseCache,
};
pub use error::{Diagnostic, Error};
pub use inspect::{Disjunction, Field};
pub use print::PrintOptions;
