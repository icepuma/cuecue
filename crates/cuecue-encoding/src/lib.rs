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
//! # Why ports instead of libraries
//!
//! `cue` accepts and rejects inputs according to its Go libraries, with their messages and
//! positions, so each codec ports the library `cue` v0.18.0 uses instead of wrapping a Rust crate:
//!
//! - **JSON:** Go's `encoding/json` scanner and encoder rules, plus how CUE reads the result
//!   (duplicate keys kept for unification, numbers as literal text). `serde_json` loses
//!   number text and source spans.
//! - **YAML:** `go.yaml.in/yaml/v3` (scanner, parser, resolver, emitter) and CUE's
//!   `internal/encoding/yaml`. `saphyr` and `yaml-rust2` are YAML 1.2 core-schema readers:
//!   they resolve `yes`, `0777` and `<<` differently, report different errors, and have no
//!   go-yaml emitter, whose quoting decides `cue export --out yaml` output.
//! - **TOML:** go-toml v2.4.3's `unstable` parser and encoder plus CUE's `encoding/toml`.
//!   `toml_edit` keeps spans but parses datetimes and numbers strictly and words errors
//!   differently. go-toml leaves datetimes to CUE's `time.Format`.
//!
//! The crate has no dependencies beyond `cuecue-syntax` (for [`FileId`] and [`Span`]).
//! Each module documents what it ports and its known gaps.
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
mod fxhash;
pub mod ini;
pub mod json;
pub mod proto;
pub mod textproto;
pub mod toml;
pub mod xml;
pub mod yaml;

pub use cuecue_syntax::{FileId, LineCol, Span};
pub use data::{
    Builder, Children, Comment, CommentPos, Data, DateTimeKind, Kind, Node, NodeId, NodeRef,
    line_col,
};
pub use error::{Error, Location};

/// `cue` reads data files through a BOM-stripping reader.
fn strip_bom(src: &str) -> &str {
    src.strip_prefix('\u{feff}').unwrap_or(src)
}
