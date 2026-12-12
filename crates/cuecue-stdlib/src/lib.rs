//! Pure-Rust implementations of CUE's standard library (`strings`, `regexp`, `time`, `encoding/*`, …).
//!
//! Functions here operate on plain Rust data (`&str`, `&[u8]`, numbers from `cuecue-num`) and are
//! bit-compatible with Go CUE v0.18.0. `cuecue-eval` binds them to CUE values; this crate knows
//! nothing about the evaluator.
//!
//! Module ownership while being built in parallel:
//! - `text`: strings, regexp, strconv, unicode/utf8, path, path/filepath, html
//! - `time`, `template`: time (Go layouts), text/template
//! - `encoding`, `crypto`, `net`, `uuid`, `math`: encoding/{base64,hex,csv}, crypto/*, net, uuid, math, math/bits

pub mod crypto;
pub mod encoding;
mod error;
pub mod math;
pub mod net;
pub mod tabwriter;
pub mod template;
pub mod text;
pub mod time;
pub mod uuid;

pub use error::StdError;
