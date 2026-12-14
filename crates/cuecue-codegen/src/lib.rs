//! CUE ⇄ Rust code generation.
//!
//! - **Rust → CUE:** `#[derive(CueSchema)]` (feature `derive`) plus [`schema`] print a CUE
//!   schema for a Rust type, following serde's data model and attributes.
//!   With the `generate` feature, `encode_type` builds an evaluator value for that type.
//! - **CUE → Rust:** [`Builder`] (feature `generate`) writes serde-derived Rust types for the
//!   definitions of a CUE file, from a build script.
//!
//! ```
//! # #[cfg(feature = "derive")] {
//! use cuecue_codegen::CueSchema;
//!
//! /// A user.
//! #[derive(CueSchema)]
//! #[serde(rename_all = "camelCase")]
//! struct User {
//!     user_name: String,
//!     #[cue(min = 18)]
//!     age: Option<u8>,
//! }
//!
//! assert_eq!(
//!     cuecue_codegen::schema::<User>().unwrap(),
//!     "// A user.\n#User: {\n\tuserName: string\n\tage?:     null | uint8 & >=18\n\t...\n}\n",
//! );
//! # }
//! ```
//!
//! # Attributes
//!
//! `#[derive(CueSchema)]` reads serde's `rename`, `rename_all`, `rename_all_fields`, `skip*`,
//! `default`, `flatten`, `tag`, `content`, `untagged`, `transparent` and
//! `deny_unknown_fields` (closed definitions; without it they stay open with `...`). Field
//! constraints come from `#[cue(...)]`:
//!
//! | attribute | CUE |
//! |---|---|
//! | `regex = "re"` | `T & =~"re"` |
//! | `min = 1`, `max = 9` | `T & >=1 & <=9` |
//! | `expr = "e"` | `T & (e)` |
//! | `type = "e"` | `e` instead of `T` (for types without a `CueSchema` impl) |
//! | `default = "e"` | `*e \| T` |

#[cfg(feature = "generate")]
mod generate;
mod schema;

#[cfg(feature = "derive")]
pub use cuecue_derive::CueSchema;
#[cfg(feature = "generate")]
pub use generate::{Builder, Error, generate_rust};
#[cfg(feature = "generate")]
pub use schema::encode_type;
pub use schema::{CueSchema, Definitions, FormatError, schema};

#[doc(hidden)]
pub mod __private {
    pub use crate::schema::{__default_json, __mangle};
    pub use serde;
}
