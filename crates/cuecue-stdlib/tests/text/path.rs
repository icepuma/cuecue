use crate::harness::{Outcome, check, ok, res, s, same_json, strs};
use cuecue_stdlib::text::path::{self as p, Os};
use serde_json::Value;

fn call(f: &str, a: &[Value]) -> Option<Outcome> {
    // The `os` argument is last and optional; each function has its own default.
    let os = |n: usize, default: Os| {
        a.get(n)
            .map_or(default, |v| Os::from_name(s(v)).expect("os"))
    };
    match f {
        "Match" => res(p::match_(s(&a[0]), s(&a[1]), os(2, Os::Unix))),
        "Clean" => ok(p::clean(s(&a[0]), os(1, Os::Unix))),
        "ToSlash" => ok(p::to_slash(s(&a[0]), os(1, Os::Unix))),
        "FromSlash" => ok(p::from_slash(s(&a[0]), os(1, Os::Unix))),
        "SplitList" => ok(p::split_list(s(&a[0]), os(1, Os::Unix))),
        "Split" => ok(p::split(s(&a[0]), os(1, Os::Unix)).to_vec()),
        "Join" => ok(p::join(&strs(&a[0]), os(1, Os::Unix))),
        "Ext" => ok(p::ext(s(&a[0]), os(1, Os::Unix))),
        "Resolve" => ok(p::resolve(s(&a[0]), s(&a[1]), os(2, Os::Unix))),
        "Rel" => res(p::rel(s(&a[0]), s(&a[1]), os(2, Os::Unix))),
        "Base" => ok(p::base(s(&a[0]), os(1, Os::Unix))),
        "Dir" => ok(p::dir(s(&a[0]), os(1, Os::Unix))),
        "IsAbs" => ok(p::is_abs(s(&a[0]), os(1, Os::Unix))),
        "VolumeName" => ok(p::volume_name(s(&a[0]), os(1, Os::Windows))),
        _ => unreachable!("unknown function {f}"),
    }
}

#[test]
fn path_agrees_with_cue() {
    check("path", call, same_json);
}
