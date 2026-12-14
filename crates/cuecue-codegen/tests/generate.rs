//! CUE → Rust: snapshots of generated code (regenerate with `UPDATE_SNAPSHOTS=1`), and the
//! round trip derive → CUE → codegen → Rust types that compile and read the derived types' JSON.

#![allow(clippy::unwrap_used, clippy::panic, dead_code)]

use std::path::Path;

#[path = "support/types.rs"]
mod types;

fn check_snapshot(name: &str, got: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name);
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(&path, got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        got, want,
        "snapshot {name} differs; rerun with UPDATE_SNAPSHOTS=1"
    );
}

#[test]
fn handwritten() {
    let src = include_str!("snapshots/handwritten.cue");
    let got = cuecue_codegen::generate_rust("handwritten.cue", src).unwrap();
    check_snapshot("handwritten.rs", &got);
}

#[test]
fn open_structs_only_capture_declared_patterns() {
    for (fields, capture) in [
        ("...", false),
        ("[string]: _, ...", true),
        (r#"[=~"^x"]: int, ..."#, true),
        (r#"[=~"^x"]: int, [=~"^y"]: bool, ..."#, false),
    ] {
        let src = format!("#Open: {{name: string, {fields}}}");
        let got = cuecue_codegen::generate_rust("open.cue", &src).unwrap();
        assert_eq!(got.contains("pub rest:"), capture, "{src}\n{got}");
        assert!(!got.contains("deny_unknown_fields"), "{src}\n{got}");
    }
}

#[test]
fn roundtrip_snapshot() {
    let got = cuecue_codegen::generate_rust("derive.cue", &types::all_schemas()).unwrap();
    check_snapshot("roundtrip.rs", &got);
}

#[test]
fn builder_writes_files() {
    let dir = std::env::temp_dir().join(format!("cuecue-codegen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cue = dir.join("api.cue");
    std::fs::write(&cue, "#A: {a: int}\n").unwrap();
    let out = cuecue_codegen::Builder::new()
        .file(&cue)
        .out_dir(&dir)
        .generate()
        .unwrap();
    assert_eq!(out, vec![dir.join("api.rs")]);
    assert!(
        std::fs::read_to_string(&out[0])
            .unwrap()
            .contains("pub struct A {")
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Definitions of imported packages are generated next to the file's own.
#[test]
fn builder_follows_imports() {
    let dir = std::env::temp_dir().join(format!("cuecue-codegen-imp-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("cue.mod")).unwrap();
    std::fs::create_dir_all(dir.join("common")).unwrap();
    std::fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"example.com/app\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("common/c.cue"),
        "package common\n#Id: {n: uint8}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("api.cue"),
        "package api\nimport \"example.com/app/common\"\n#A: {id: common.#Id, ids: [...common.#Id]}\n",
    )
    .unwrap();
    let out = cuecue_codegen::Builder::new()
        .file(dir.join("api.cue"))
        .out_dir(&dir)
        .generate()
        .unwrap();
    let got = std::fs::read_to_string(&out[0]).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert!(got.contains("pub id: CommonId,"), "{got}");
    assert!(got.contains("pub ids: Vec<CommonId>,"), "{got}");
    assert!(
        got.contains("pub struct CommonId {\n    pub n: u8,"),
        "{got}"
    );
}

#[test]
fn invalid_cue_is_an_error() {
    assert!(cuecue_codegen::generate_rust("x.cue", "#A: {").is_err());
    assert!(cuecue_codegen::generate_rust("x.cue", "#A: int & \"s\"\n").is_err());
    // Repeated declarations unify.
    let got = cuecue_codegen::generate_rust("x.cue", "#A: int\n#A: >0 & <300\n").unwrap();
    assert!(got.contains("pub type A = u16;"), "{got}");
}

#[allow(unreachable_pub, clippy::all, clippy::pedantic)]
mod handwritten_types {
    include!("snapshots/handwritten.rs");
}

#[allow(unreachable_pub, clippy::all, clippy::pedantic)]
mod roundtrip_types {
    include!("snapshots/roundtrip.rs");
}

/// Optional fields serialize as `null` from serde but are omitted by the generated types.
fn strip_nulls(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => m
            .into_iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k, strip_nulls(v)))
            .collect(),
        serde_json::Value::Array(a) => a.into_iter().map(strip_nulls).collect(),
        v => v,
    }
}

/// Values that the derived types accept read into the generated types and serialize the same.
#[test]
fn roundtrip_values() {
    use roundtrip_types as g;
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use types as d;
    fn rt<D: DeserializeOwned + Serialize, G: DeserializeOwned + Serialize>(
        v: &serde_json::Value,
    ) -> Result<(), String> {
        let want = serde_json::to_value(serde_json::from_value::<D>(v.clone()).unwrap()).unwrap();
        let got: G = serde_json::from_value(want.clone()).map_err(|e| format!("{v}: {e}"))?;
        let got = strip_nulls(serde_json::to_value(&got).unwrap());
        if got == strip_nulls(want) {
            Ok(())
        } else {
            Err(format!("{v}: read back as {got}"))
        }
    }
    let mut failures = Vec::new();
    for (def, v, valid) in types::samples() {
        if !valid {
            continue;
        }
        let r = match def {
            "#User" => rt::<d::User, g::User>(&v),
            "#Shape" => rt::<d::Shape, g::Shape>(&v),
            "#Event" => rt::<d::Event, g::Event>(&v),
            "#Msg" => rt::<d::Msg, g::Msg>(&v),
            "#Num" => rt::<d::Num, g::Num>(&v),
            "#Point" => rt::<d::Point, g::Point>(&v),
            "#Marker" => rt::<d::Marker, g::Marker>(&v),
            "#Tree_int32" => rt::<d::Tree<i32>, g::TreeInt32>(&v),
            "#Page_User" => rt::<d::Page<d::User>, g::PageUser>(&v),
            "#Doc" => rt::<d::Doc, g::Doc>(&v),
            "#Labels" => rt::<d::Labels, g::Labels>(&v),
            "#Config" => rt::<d::Config, g::Config>(&v),
            "#widget" => rt::<d::Widget, g::Widget>(&v),
            d => Err(format!("no generated type for {d}")),
        };
        if let Err(e) = r {
            failures.push(e);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
