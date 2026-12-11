//! Data formats for cuecue: JSON, YAML and TOML decoding and encoding, matching Go CUE v0.18.0.
//!
//! Decoders turn input text into a [`Data`] tree whose every node carries the byte [`Span`] it
//! came from, so that the evaluator can report positions in data files (`cue vet schema.cue
//! data.yaml`). Encoders write a [`Data`] tree exactly as `cue export --out <format>` does.
//!
//! The crate knows nothing about the evaluator: values are plain data. Converting a [`Data`]
//! into CUE values is the binding layer's job; walk it with [`Data::documents`],
//! [`NodeRef::items`] and [`NodeRef::entries`]. Numbers stay literal text, so nothing is lost
//! to floating point.
//!
//! ```
//! use cuecue_encoding::{json, FileId, Kind};
//!
//! let data = json::decode(r#"{"a": [1, 2.50]}"#, FileId(0)).unwrap();
//! let root = data.root().unwrap();
//! let (key, list) = root.entries().next().unwrap();
//! assert_eq!(key.as_str(), Some("a"));
//! assert_eq!(list.items().nth(1).unwrap().kind(), &Kind::Float("2.50".into()));
//! assert_eq!(json::encode(root, "", false), r#"{"a":[1,2.50]}"#);
//! ```

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::panic))]

mod base64;
mod data;
mod error;
pub mod json;
pub mod toml;
pub mod yaml;

pub use cuecue_syntax::{FileId, LineCol, Span};
pub use data::{Builder, Children, Data, DateTimeKind, Kind, Node, NodeId, NodeRef, line_col};
pub use error::{Error, Location};

/// `cue` reads data files through a BOM-stripping reader.
fn strip_bom(src: &str) -> &str {
    src.strip_prefix('\u{feff}').unwrap_or(src)
}
