#![cfg(feature = "serde")]

use cuecue::Context;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Task {
    Idle,
    Run(String),
    Copy(String, String),
    Retry { count: u32 },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Plan {
    #[serde(rename = "job-id")]
    id: u128,
    steps: Vec<Task>,
    weights: BTreeMap<i16, i128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel: Option<u16>,
}

#[test]
fn rust_plan_uses_cue_constraints_and_defaults() -> Result<(), cuecue::Error> {
    let mut ctx = Context::new();
    let schema = ctx
        .compile_str(
            "schema.cue",
            r#"
        "job-id": int & >0
        steps: [...(string | close({Run: string}) | close({Copy: [string, string]}) | close({Retry: {count: uint32}}))]
        weights: [string]: int
        parallel: *2 | (uint16 & >=1)
    "#,
        )
        ?;
    let mut plan = Plan {
        id: u128::MAX,
        steps: vec![
            Task::Idle,
            Task::Run("test".into()),
            Task::Copy("a".into(), "b".into()),
            Task::Retry { count: 3 },
        ],
        weights: BTreeMap::from([(-1, i128::MIN), (42, i128::MAX)]),
        parallel: None,
    };
    let encoded = ctx.encode(&plan)?;
    assert_eq!(ctx.decode::<Plan>(encoded)?, plan);
    let merged = ctx.unify(&[schema, encoded]);
    plan.parallel = Some(2);
    assert_eq!(ctx.decode::<Plan>(merged)?, plan);
    plan.parallel = Some(0);
    let invalid = ctx.encode(&plan)?;
    let conflict = ctx.unify(&[schema, invalid]);
    let err = ctx
        .decode::<Plan>(conflict)
        .expect_err("parallel must be positive");
    assert!(err.to_string().contains("parallel"), "{err}");
    Ok(())
}

#[test]
fn nil_is_any_applies_only_to_none_in_this_call() -> Result<(), cuecue::Error> {
    let mut ctx = Context::new();
    let options = cuecue::EncodeOptions { nil_is_any: true };
    let top = ctx.encode_with(&None::<i32>, options)?;
    assert_eq!(ctx.incomplete_kind(top), cuecue::Kind::TOP);

    let data = BTreeMap::from([("items", [None, Some(2)])]);
    let value = ctx.encode_with(&data, options)?;
    let schema = ctx.compile_str("items.cue", "items: [1, int]")?;
    let filled = ctx.unify(&[value, schema]);
    assert_eq!(
        ctx.decode::<BTreeMap<String, [i32; 2]>>(filled)?["items"],
        [1, 2]
    );

    let unit = ctx.encode_with(&(), options)?;
    assert_eq!(ctx.export_json(unit)?, "null");
    let default = ctx.encode(&None::<i32>)?;
    assert_eq!(ctx.export_json(default)?, "null");
    Ok(())
}
