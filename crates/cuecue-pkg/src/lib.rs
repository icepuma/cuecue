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
pub mod crypto;
mod data;
pub mod encoding;
mod equal;
pub mod html;
pub mod list;
pub mod math;
pub mod net;
pub mod path;
pub mod regexp;
pub mod strconv;
pub mod strings;
pub mod r#struct;
pub mod text;
pub mod time;
pub mod tool;
pub mod uuid;

use cuecue_eval::builtin::{Package, Registry};

/// Every builtin package, in registration order.
pub fn packages() -> Vec<Package> {
    vec![
        crypto::ed25519(),
        crypto::hmac(),
        crypto::md5(),
        crypto::sha1(),
        crypto::sha256(),
        crypto::sha512(),
        encoding::base64::package(),
        encoding::csv::package(),
        encoding::hex::package(),
        encoding::json::package(),
        encoding::yaml::package(),
        encoding::toml::package(),
        html::package(),
        list::package(),
        math::package(),
        math::bits::package(),
        net::package(),
        path::package(),
        regexp::package(),
        strconv::package(),
        strings::package(),
        r#struct::package(),
        text::tabwriter::package(),
        text::template::package(),
        time::package(),
        tool::cli(),
        tool::exec(),
        tool::file(),
        tool::http(),
        tool::os(),
        uuid::package(),
    ]
}

/// Registers every builtin package.
pub fn register_all(reg: &mut Registry) {
    for p in packages() {
        reg.register(p);
    }
}
