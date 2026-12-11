//! Embedding API: load CUE instances, evaluate them and export JSON.
//!
//! ```
//! let mut ctx = cuecue::Context::new();
//! let v = ctx.compile_str("in.cue", "a: 1\nb: a + 1").unwrap();
//! assert_eq!(ctx.export_json(v).unwrap(), r#"{"a":1,"b":2}"#);
//! ```

mod context;
mod error;

pub use context::{Context, Value};
pub use cuecue_eval::builtin::Registry;
pub use cuecue_load::{FileSystem, MemFs, OsFs};
pub use error::{Diagnostic, Error};
