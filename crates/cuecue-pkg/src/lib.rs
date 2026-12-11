//! CUE's builtin packages bound to the cuecue evaluator.
//!
//! Each module exposes `package()` for one CUE package; [`register_all`] adds them all to a
//! [`Registry`]. The pure logic lives in `cuecue-stdlib`, `cuecue-num` and `cuecue-encoding`;
//! packages whose logic is about CUE values (`list`, `struct`, `encoding/json`) work on
//! [`Val`](cuecue_eval::builtin::Val) here.

// Builtin glue is dense with short-lived bindings (`c`, `v`, `a`, `b`).
// Package tables are long by nature.
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines
)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::panic))]

mod arg;
mod equal;
pub mod list;
pub mod math;
pub mod strings;
pub mod r#struct;

use cuecue_eval::builtin::{Package, Registry};

/// Every builtin package, in registration order.
pub fn packages() -> Vec<Package> {
    vec![
        list::package(),
        math::package(),
        math::bits::package(),
        strings::package(),
        r#struct::package(),
    ]
}

/// Registers every builtin package.
pub fn register_all(reg: &mut Registry) {
    for p in packages() {
        reg.register(p);
    }
}
