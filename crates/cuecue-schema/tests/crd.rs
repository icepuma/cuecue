//! Differential tests for CRD extraction: Go v0.18.0's `TestDecodeCRD` expectations
//! (`out/decodeCRD/...` in `tests/data/jsonschema/txtar`) and the `cue get crd` goldens of
//! `cmd/cue/cmd/testdata/script/get_crd_*.txtar`.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::case_sensitive_file_extension_comparisons
)]

mod common;

use common::{archives, section, tag};
use cuecue_encoding::FileId;
use cuecue_schema::crd::{self, Config};
use cuecue_schema::jsonschema::Format;

fn run(name: &str, src: &str, cfg: &Config) -> Result<Vec<crd::Crd>, String> {
    let format = Format::from_name(name);
    let data = match format {
        Format::Yaml => cuecue_encoding::yaml::decode_stream(src, FileId(0)),
        _ => cuecue_encoding::json::decode(src, FileId(0)),
    }
    .map_err(|e| e.to_string())?;
    crd::extract(&data, name, src, format, cfg).map_err(|e| e.to_string())
}

#[test]
fn go_testdata_decode_crd() {
    let (mut pass, mut total) = (0, 0);
    let mut failed = Vec::new();
    for (name, comment, sections) in archives("jsonschema/txtar") {
        if tag(&comment, "version") != Some("k8sCRD") {
            continue;
        }
        let want: Vec<_> = sections
            .iter()
            .filter_map(|(k, v)| Some((k.strip_prefix("out/decodeCRD/extractCRD/")?, v.as_str())))
            .collect();
        if want.is_empty() {
            continue;
        }
        let (file, src) = sections
            .iter()
            .find(|(k, _)| k.starts_with("schema."))
            .unwrap();
        let cfg = Config {
            target_language_version: tag(&comment, "targetLanguageVersion").unwrap_or("").into(),
            ..Config::default()
        };
        let mut got = Vec::new();
        match run(file, src, &cfg) {
            Err(e) => got.push(("error".to_owned(), format!("{e}\n"))),
            Ok(crds) => {
                for (i, c) in crds.iter().enumerate() {
                    let mut vs: Vec<_> = c.versions.iter().collect();
                    vs.sort_by(|a, b| a.name.cmp(&b.name));
                    for v in vs {
                        got.push((format!("{i}/{}", v.name), format!("{}\n", v.source.trim())));
                    }
                }
            }
        }
        let ok = got.len() == want.len()
            && got
                .iter()
                .zip(&want)
                .all(|((gk, gv), (wk, wv))| gk == wk && gv == wv);
        total += 1;
        if ok {
            pass += 1;
        } else {
            if std::env::var_os("CUECUE_SCHEMA_FAILURES").is_some() {
                eprintln!("=== {name}\n--- want\n{want:#?}\n--- got\n{got:#?}");
            }
            failed.push(name);
        }
    }
    eprintln!("decodeCRD: {pass}/{total} agree; failing: {failed:?}");
    assert_eq!(failed, Vec::<String>::new());
}

#[test]
fn cue_get_crd_goldens() {
    let cfg = Config {
        definition: true,
        ..Config::default()
    };
    let mut checked = 0;
    for (name, _, sections) in archives("cmd") {
        for (file, src) in sections.iter().filter(|(k, _)| k.ends_with(".yaml")) {
            let Ok(crds) = run(file, src, &cfg) else {
                continue;
            };
            for c in crds {
                for v in &c.versions {
                    // The goldens are named after the singular, or for the multi-document
                    // input `foo-multi`.
                    let golden = [
                        format!("{}-multi.cue.golden", c.singular),
                        format!("{}.cue.golden", c.singular),
                    ];
                    let multi = file.starts_with("multi");
                    let want = golden
                        .iter()
                        .filter(|g| multi || !g.contains("-multi"))
                        .find_map(|g| section(&sections, g));
                    let Some(want) = want else { continue };
                    assert_eq!(v.source, want, "{name}: {file} {}", v.name);
                    checked += 1;
                }
            }
        }
    }
    assert_eq!(checked, 4);
}
