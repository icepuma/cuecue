//! `html`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Package, Val};
use cuecue_stdlib::text::html;

pub fn package() -> Package {
    let s = Kind::STRING;
    Package::new("html")
        .func("Escape", &[s], s, |c| {
            Ok(Val::string(html::escape(&c.string(0)?)))
        })
        .func("Unescape", &[s], s, |c| {
            Ok(Val::string(html::unescape(&c.string(0)?)))
        })
}
