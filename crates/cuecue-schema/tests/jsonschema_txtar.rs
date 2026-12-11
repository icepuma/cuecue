//! Differential test against Go CUE v0.18.0's `encoding/jsonschema/testdata/txtar`
//! (vendored under `tests/data/jsonschema/txtar`): each archive holds a schema and the
//! expected `Extract` output (`out/decode/extract`) or error details.
//!
//! `CUECUE_SCHEMA_FAILURES=1` prints a diff for each failing case.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use cuecue_schema::jsonschema::{self, Config, CuePath, Selector, Version};

pub fn parse_txtar(text: &str) -> (String, Vec<(String, String)>) {
    let mut comment = String::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        let l = line.trim_end_matches('\n');
        if let Some(name) = l.strip_prefix("-- ").and_then(|r| r.strip_suffix(" --")) {
            sections.push((name.trim().to_owned(), String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
        } else {
            comment.push_str(line);
        }
    }
    (comment, sections)
}

fn tag<'a>(comment: &'a str, name: &str) -> Option<&'a str> {
    comment.lines().find_map(|l| {
        let rest = l.strip_prefix('#')?.strip_prefix(name)?;
        if rest.is_empty() {
            Some("")
        } else {
            rest.strip_prefix(':').map(str::trim)
        }
    })
}

fn last_def(loc: &jsonschema::SchemaLoc) -> Result<(String, CuePath), String> {
    match loc.path.selectors().last() {
        Some(s) if loc.is_local => Ok((
            String::new(),
            CuePath(vec![Selector::Def(format!("#{}", s.unquoted()))]),
        )),
        _ => Err(format!("external reference {} not supported", loc.id)),
    }
}

/// Runs one archive; `None` when Go skips it.
fn run(comment: &str, sections: &[(String, String)]) -> Option<Result<String, String>> {
    let file = |n: &str| {
        sections
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.as_str())
    };
    let (name, src) = match (file("schema.json"), file("schema.yaml")) {
        (Some(s), None) => ("schema.json", s),
        (None, Some(s)) => ("schema.yaml", s),
        _ => return Some(Err("no schema".into())),
    };
    let mut cfg = Config::default();
    if let Some(v) = tag(comment, "version") {
        match v {
            "openapi" => {
                cfg.default_version = Version::OpenApi;
                cfg.map_ref = Some(Box::new(last_def));
                cfg.root = "#/components/schemas/".into();
                cfg.strict_keywords = true;
            }
            "k8sAPI" => {
                cfg.default_version = Version::KubernetesApi;
                cfg.root = "#/components/schemas/".into();
                cfg.strict_keywords = true;
            }
            "k8sCRD" => {
                if src.trim_start().starts_with('[') || src.trim_start().starts_with("- ") {
                    return None;
                }
                cfg.default_version = Version::KubernetesCrd;
                cfg.root = "#/spec/versions/0/schema/openAPIV3Schema".into();
                cfg.strict_keywords = true;
                cfg.single_root = true;
            }
            v => cfg.default_version = Version::parse(v).expect("version"),
        }
    }
    if let Some(r) = tag(comment, "root") {
        cfg.root = r.into();
    }
    if let Some(r) = tag(comment, "roots") {
        cfg.roots = Some(r.split_whitespace().map(str::to_owned).collect());
        cfg.map_ref = Some(Box::new(last_def));
    }
    cfg.strict = tag(comment, "strict").is_some();
    cfg.strict_features = tag(comment, "strictFeatures").is_some();
    cfg.strict_keywords |= tag(comment, "strictKeywords").is_some();
    cfg.allow_non_existent_root = tag(comment, "allowNonExistentRoot").is_some();
    cfg.open_only_when_explicit = tag(comment, "openOnlyWhenExplicit").is_some();
    cfg.single_root |= tag(comment, "singleRoot").is_some();
    cfg.pkg_name = tag(comment, "pkgName").unwrap_or("").into();
    cfg.target_language_version = tag(comment, "targetLanguageVersion").unwrap_or("").into();
    Some(match jsonschema::extract_str(name, src, &cfg) {
        Ok(s) => Ok(format!("{}\n", s.trim())),
        Err(e) => Ok(format!("ERROR:\n{}", e.details())),
    })
}

#[test]
fn go_testdata_txtar() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/jsonschema/txtar");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    let show = std::env::var_os("CUECUE_SCHEMA_FAILURES").is_some();
    let (mut pass, mut total, mut failed) = (0, 0, Vec::new());
    for p in names {
        let text = std::fs::read_to_string(&p).unwrap();
        let (comment, sections) = parse_txtar(&text);
        let Some(want) = sections
            .iter()
            .find(|(k, _)| k == "out/decode/extract" || k == "out/decode-v3/extract")
            .map(|(_, v)| v.clone())
        else {
            continue;
        };
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let Some(got) = run(&comment, &sections) else {
            continue;
        };
        total += 1;
        let got = got.unwrap_or_else(|e| format!("HARNESS: {e}"));
        if got == want {
            pass += 1;
        } else {
            if show {
                eprintln!("=== {name}\n--- want\n{want}--- got\n{got}");
            }
            failed.push(name);
        }
    }
    eprintln!("jsonschema txtar: {pass}/{total} agree; failing: {failed:?}");
    let unexpected: Vec<_> = failed
        .iter()
        .filter(|f| !KNOWN_FAILURES.contains(&f.as_str()))
        .collect();
    assert!(unexpected.is_empty(), "new failures: {unexpected:?}");
}

/// Go breaks these lines where input line numbers differ, which needs positions with offsets
/// that `cuecue-format` cannot yet be given from outside.
const KNOWN_FAILURES: &[&str] = &[
    "allof_unify_k8s.txtar",
    "issue3176.txtar",
    "k8s_group_kind_version.txtar",
    "k8s_group_kind_version_without_fields.txtar",
    "object.txtar",
    "refsiblingtypes_openapi.txtar",
    "unsupported.txtar",
];
