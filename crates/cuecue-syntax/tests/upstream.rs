//! Parse every upstream file. Go's `cue fmt --files -` bypasses package loading.

#[path = "data/cases.rs"]
mod corpus;

#[test]
fn upstream_conformance() {
    let cases = corpus::cases();
    let mut mismatches = Vec::new();
    for &(result, name, src) in &cases {
        let r = cuecue_syntax::parse_file(src, cuecue_syntax::FileId(0));
        if r.diagnostics.is_empty() != (result != "err") {
            mismatches.push(format!("{name}: cue {result}, cuecue {:?}", r.diagnostics));
        }
    }
    let agree = cases.len() - mismatches.len();
    eprintln!("upstream syntax: {agree}/{} agree", cases.len());
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
