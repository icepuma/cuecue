//! Compile errors of `#[derive(CueSchema)]`. Regenerate the `.stderr` files with `TRYBUILD=overwrite`.

#[test]
fn ui() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
