//! Text packages: `strings`, `regexp`, `strconv`, `path`, `html`.
//!
//! CUE v0.18.0 has no `unicode/utf8` or `path/filepath` packages; `path` takes the OS
//! (`unix`, `windows`, `plan9`) as an argument instead.

pub mod html;
pub mod path;
pub mod regexp;
pub mod strconv;
pub mod strings;
mod unicode;
