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
    .into_iter()
    .map(|p| match cue_text(p.path()) {
        Some(src) => p.cue_source(src),
        None => p,
    })
    .collect()
}

/// The CUE source Go declares package `path` with (its `pkg.go`'s `CUE`), verbatim: function
/// signatures and the package's other declarations.
fn cue_text(path: &str) -> Option<&'static str> {
    Some(match path {
        "crypto/ed25519" => include_str!("cue/crypto/ed25519.cue"),
        "crypto/hmac" => include_str!("cue/crypto/hmac.cue"),
        "crypto/md5" => include_str!("cue/crypto/md5.cue"),
        "crypto/sha1" => include_str!("cue/crypto/sha1.cue"),
        "crypto/sha256" => include_str!("cue/crypto/sha256.cue"),
        "crypto/sha512" => include_str!("cue/crypto/sha512.cue"),
        "encoding/base64" => include_str!("cue/encoding/base64.cue"),
        "encoding/csv" => include_str!("cue/encoding/csv.cue"),
        "encoding/hex" => include_str!("cue/encoding/hex.cue"),
        "encoding/json" => include_str!("cue/encoding/json.cue"),
        "encoding/toml" => include_str!("cue/encoding/toml.cue"),
        "encoding/yaml" => include_str!("cue/encoding/yaml.cue"),
        "html" => include_str!("cue/html.cue"),
        "list" => include_str!("cue/list.cue"),
        "math" => include_str!("cue/math.cue"),
        "math/bits" => include_str!("cue/math/bits.cue"),
        "net" => include_str!("cue/net.cue"),
        "path" => include_str!("cue/path.cue"),
        "regexp" => include_str!("cue/regexp.cue"),
        "strconv" => include_str!("cue/strconv.cue"),
        "strings" => include_str!("cue/strings.cue"),
        "struct" => include_str!("cue/struct.cue"),
        "text/tabwriter" => include_str!("cue/text/tabwriter.cue"),
        "text/template" => include_str!("cue/text/template.cue"),
        "time" => include_str!("cue/time.cue"),
        "tool/cli" => include_str!("cue/tool/cli.cue"),
        "tool/exec" => include_str!("cue/tool/exec.cue"),
        "tool/file" => include_str!("cue/tool/file.cue"),
        "tool/http" => include_str!("cue/tool/http.cue"),
        "tool/os" => include_str!("cue/tool/os.cue"),
        "uuid" => include_str!("cue/uuid.cue"),
        _ => return None,
    })
}

/// Registers every builtin package.
pub fn register_all(reg: &mut Registry) {
    for p in packages() {
        reg.register(p);
    }
}
