//! `#[derive(CueSchema)]`: snapshots of the generated CUE (regenerate with `UPDATE_SNAPSHOTS=1`),
//! checks that every schema parses and compiles with cuecue, and, when `cue` is on `PATH`, that
//! `cue vet` accepts serde_json-serialized values (and rejects bad ones).

#![allow(clippy::unwrap_used)]

#[path = "support/types.rs"]
mod types;

use std::path::Path;
use std::process::Command;

use cuecue_codegen::schema;
use types::{Meters, User, all_schemas, samples};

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
fn snapshots() {
    let all = all_schemas();
    check_snapshot("derive.cue", &all);
    // Parses (format_source above) and compiles with cuecue.
    cuecue::Context::new()
        .compile_str("derive.cue", &all)
        .unwrap();
    // A root without its own definition.
    assert_eq!(schema::<Meters>().unwrap().trim(), "");
    assert!(
        schema::<User>()
            .unwrap()
            .starts_with("// A user account.\n#User: {")
    );
}

#[test]
fn cue_vet_accepts_serialized_values() {
    if Command::new("cue").arg("version").output().is_err() {
        eprintln!("skipped: no `cue` on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!("cuecue-derive-vet-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("schema.cue"), all_schemas()).unwrap();
    let mut failures = Vec::new();
    for (i, (def, value, valid)) in samples().into_iter().enumerate() {
        let data = dir.join(format!("{i}.json"));
        std::fs::write(&data, value.to_string()).unwrap();
        let out = Command::new("cue")
            .arg("vet")
            .arg("-d")
            .arg(def)
            .arg(dir.join("schema.cue"))
            .arg(&data)
            .output()
            .unwrap();
        if out.status.success() != valid {
            failures.push(format!(
                "{def} {value}: expected {}, cue says:\n{}",
                if valid { "valid" } else { "invalid" },
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[expect(dead_code, reason = "only the schemas of these types are tested")]
mod collide {
    mod billing {
        #[derive(cuecue_codegen::CueSchema)]
        pub(crate) struct User {
            pub(crate) iban: String,
        }
    }

    mod shop {
        pub(crate) mod billing {
            #[derive(cuecue_codegen::CueSchema)]
            pub(crate) struct User {
                pub(crate) card: String,
            }
        }
    }

    mod people {
        #[derive(cuecue_codegen::CueSchema)]
        pub(crate) struct User {
            pub(crate) name: String,
        }
    }

    #[derive(cuecue_codegen::CueSchema)]
    pub(crate) struct Accounts {
        owner: people::User,
        payer: billing::User,
        card: shop::billing::User,
        again: billing::User,
    }
}

/// Same-named types in different modules get separate definitions: the first keeps its
/// name, later ones are prefixed with their module path until the name is free.
#[test]
fn same_named_types() {
    assert_eq!(
        schema::<collide::Accounts>().unwrap(),
        "#Accounts: {
\towner: #User
\tpayer: #billing_User
\tcard:  #shop_billing_User
\tagain: #billing_User
\t...
}

#User: {
\tname: string
\t...
}

#billing_User: {
\tiban: string
\t...
}

#shop_billing_User: {
\tcard: string
\t...
}
"
    );
}
