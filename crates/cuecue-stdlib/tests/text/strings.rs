use crate::harness::{Outcome, b, bytes_out, check, i, ok, res, s, same_json, strs};
use cuecue_stdlib::text::strings as st;
use serde_json::Value;

fn call(f: &str, a: &[Value]) -> Option<Outcome> {
    match f {
        "ByteAt" => res(st::byte_at(b(&a[0]), i(&a[1]))),
        "ByteSlice" => Some(
            st::byte_slice(b(&a[0]), i(&a[1]), i(&a[2]))
                .map(bytes_out)
                .map_err(|e| e.to_string()),
        ),
        "Runes" => ok(st::runes(s(&a[0]))
            .into_iter()
            .map(u32::from)
            .collect::<Vec<_>>()),
        "Repeat" => res(st::repeat(s(&a[0]), i(&a[1]))),
        "MinRunes" => ok(st::min_runes(s(&a[0]), i(&a[1]))),
        "MaxRunes" => ok(st::max_runes(s(&a[0]), i(&a[1]))),
        "ToTitle" => ok(st::to_title(s(&a[0]))),
        "ToCamel" => ok(st::to_camel(s(&a[0]))),
        "SliceRunes" => res(st::slice_runes(s(&a[0]), i(&a[1]), i(&a[2]))),
        "Compare" => ok(st::compare(s(&a[0]), s(&a[1]))),
        "Count" => ok(st::count(s(&a[0]), s(&a[1]))),
        "Contains" => ok(st::contains(s(&a[0]), s(&a[1]))),
        "ContainsAny" => ok(st::contains_any(s(&a[0]), s(&a[1]))),
        "Index" => ok(st::index(s(&a[0]), s(&a[1]))),
        "LastIndex" => ok(st::last_index(s(&a[0]), s(&a[1]))),
        "IndexAny" => ok(st::index_any(s(&a[0]), s(&a[1]))),
        "LastIndexAny" => ok(st::last_index_any(s(&a[0]), s(&a[1]))),
        "SplitN" => ok(st::split_n(s(&a[0]), s(&a[1]), i(&a[2]))),
        "SplitAfterN" => ok(st::split_after_n(s(&a[0]), s(&a[1]), i(&a[2]))),
        "Split" => ok(st::split(s(&a[0]), s(&a[1]))),
        "SplitAfter" => ok(st::split_after(s(&a[0]), s(&a[1]))),
        "Fields" => ok(st::fields(s(&a[0]))),
        "Join" => ok(st::join(&strs(&a[0]), s(&a[1]))),
        "HasPrefix" => ok(st::has_prefix(s(&a[0]), s(&a[1]))),
        "HasSuffix" => ok(st::has_suffix(s(&a[0]), s(&a[1]))),
        "ToUpper" => ok(st::to_upper(s(&a[0]))),
        "ToLower" => ok(st::to_lower(s(&a[0]))),
        "Trim" => ok(st::trim(s(&a[0]), s(&a[1]))),
        "TrimLeft" => ok(st::trim_left(s(&a[0]), s(&a[1]))),
        "TrimRight" => ok(st::trim_right(s(&a[0]), s(&a[1]))),
        "TrimSpace" => ok(st::trim_space(s(&a[0]))),
        "TrimPrefix" => ok(st::trim_prefix(s(&a[0]), s(&a[1]))),
        "TrimSuffix" => ok(st::trim_suffix(s(&a[0]), s(&a[1]))),
        "Replace" => ok(st::replace(s(&a[0]), s(&a[1]), s(&a[2]), i(&a[3]))),
        _ => unreachable!("unknown function {f}"),
    }
}

#[test]
fn strings_agree_with_cue() {
    check("strings", call, same_json);
}
