#![cfg(all(feature = "derive", feature = "generate"))]

#[path = "support/types.rs"]
mod types;

use cuecue::{Context, Error};
use cuecue_codegen::{CueSchema, Definitions, encode_type};
use std::collections::BTreeMap;

#[test]
fn derived_constraints_accept_the_same_samples_as_cue_vet() -> Result<(), Error> {
    let mut ctx = Context::new();
    let schemas = BTreeMap::from([
        ("#User", encode_type::<types::User>(&mut ctx)?),
        ("#Shape", encode_type::<types::Shape>(&mut ctx)?),
        ("#Event", encode_type::<types::Event>(&mut ctx)?),
        ("#Msg", encode_type::<types::Msg>(&mut ctx)?),
        ("#Num", encode_type::<types::Num>(&mut ctx)?),
        ("#Point", encode_type::<types::Point>(&mut ctx)?),
        ("#Marker", encode_type::<types::Marker>(&mut ctx)?),
        ("#Tree_int32", encode_type::<types::Tree<i32>>(&mut ctx)?),
        (
            "#Page_User",
            encode_type::<types::Page<types::User>>(&mut ctx)?,
        ),
        ("#Doc", encode_type::<types::Doc>(&mut ctx)?),
        ("#Labels", encode_type::<types::Labels>(&mut ctx)?),
        ("#Config", encode_type::<types::Config>(&mut ctx)?),
        ("#widget", encode_type::<types::Widget>(&mut ctx)?),
    ]);
    for (name, sample, want) in types::samples() {
        let data = ctx.encode(&sample)?;
        let checked = ctx.unify(&[schemas[name], data]);
        let result = ctx.validate(checked, true);
        assert_eq!(result.is_ok(), want, "{name} {sample} {result:?}");
    }
    Ok(())
}

#[test]
fn inline_roots_keep_constraints_and_named_children() -> Result<(), Error> {
    let mut ctx = Context::new();
    let byte = encode_type::<u8>(&mut ctx)?;
    let roles = encode_type::<Option<Vec<types::Role>>>(&mut ctx)?;
    let pair = encode_type::<[i16; 2]>(&mut ctx)?;
    for (schema, text, want) in [
        (byte, "255", true),
        (byte, "256", false),
        (byte, "-1", false),
        (roles, "null", true),
        (roles, r#"["guest"]"#, true),
        (roles, r#"["unknown"]"#, false),
        (pair, "[1,2]", true),
        (pair, "[1]", false),
        (pair, "[1,32768]", false),
    ] {
        let v = ctx.compile_str("data.cue", text)?;
        let checked = ctx.unify(&[schema, v]);
        assert_eq!(ctx.validate(checked, true).is_ok(), want, "{text}");
    }
    Ok(())
}

#[test]
fn invalid_schema_is_a_compile_error() {
    struct Bad;
    impl CueSchema for Bad {
        fn cue_type(_: &mut Definitions) -> String {
            "missing".into()
        }
    }
    let err = encode_type::<Bad>(&mut Context::new()).expect_err("missing reference");
    assert_eq!(err.diagnostics[0].msg, r#"reference "missing" not found"#);
}
