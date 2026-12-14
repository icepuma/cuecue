//! JSON Schema, `OpenAPI` and Kubernetes CRD conversion for cuecue, matching Go CUE v0.18.0's
//! `encoding/jsonschema` and `encoding/openapi`.
//!
//! - [`jsonschema::extract`]: JSON Schema (draft 4 to 2020-12, `OpenAPI` 3.0 schema objects,
//!   Kubernetes API and CRD schemas) to CUE source, as `cue import jsonschema:` produces it.
//! - [`openapi::extract`]: `OpenAPI` 3 `components.schemas` to CUE definitions, as
//!   `cue import openapi:` produces them.
//! - [`crd::extract`]: Kubernetes CRDs to CUE packages, as `cue get crd` writes them.
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::match_same_arms,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::single_match_else
)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::panic))]

pub mod crd;
pub mod cue;
pub mod generate;
mod interpret;
pub mod jsonschema;
mod lit;
pub mod openapi;
mod out;
mod path;
mod url;

pub use interpret::{convert, embed_decoder, experiment, interpreter};

/// [`cuecue::registry()`] with the builtin packages built on this crate (`encoding/openapi`),
/// for [`cuecue::Context::with_registry`]: the standard library as `cue` has it.
#[must_use]
pub fn registry() -> cuecue::Registry {
    let mut reg = cuecue::registry();
    reg.register(openapi::package());
    reg
}
