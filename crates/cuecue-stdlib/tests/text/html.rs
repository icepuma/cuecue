use crate::harness::{Outcome, check, ok, s, same_json};
use cuecue_stdlib::text::html;
use serde_json::Value;

fn call(f: &str, a: &[Value]) -> Option<Outcome> {
    match f {
        "Escape" => ok(html::escape(s(&a[0]))),
        "Unescape" => ok(html::unescape(s(&a[0]))),
        _ => unreachable!("unknown function {f}"),
    }
}

#[test]
fn html_agrees_with_cue() {
    check("html", call, same_json);
}
