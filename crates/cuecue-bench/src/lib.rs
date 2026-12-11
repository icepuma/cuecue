//! Benchmark corpus under `tests/bench/cases` (see `scripts/bench-corpus.py`)
//! and the oracle's timings for it in `tests/bench/oracle-timings.json`
//! (written by `scripts/bench-oracle.sh`).
//!
//! Bench cases use the conformance txtar format without an expectation, so
//! they load as [`Expect::Skip`]. `vendor:` lines resolve under
//! `tests/conformance/vendor`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub use cuecue_conformance::{Case, Expect, Runner};
use serde_json::Value;

/// The implementation under test. None until the evaluator can export; every
/// bench target and the `compare` binary skip while this is None.
pub fn runner() -> Option<Box<dyn Runner>> {
    None
}

/// `tests/bench` of this workspace.
pub fn bench_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/bench")
}

/// Loads every case under `tests/bench/cases`, sorted by id.
pub fn load_bench() -> Result<Vec<Case>, String> {
    let cases = bench_dir().join("cases");
    let vendor_root = cuecue_conformance::corpus_dir();
    let mut paths = Vec::new();
    collect(&cases, &mut paths).map_err(|e| format!("{}: {e}", cases.display()))?;
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let rel = path.strip_prefix(&cases).unwrap_or(&path);
        let id = rel.with_extension("").to_string_lossy().replace('\\', "/");
        let text = fs::read_to_string(&path).map_err(|e| format!("{id}: {e}"))?;
        // Bench cases carry no expectation; the conformance loader wants one.
        let text = format!("{text}-- expect/skip --\nbench input\n");
        out.push(cuecue_conformance::load_case(&vendor_root, &id, &text)?);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let path = e?.path();
        if path.is_dir() {
            collect(&path, out)?;
        } else if path.extension().is_some_and(|x| x == "txtar") {
            out.push(path);
        }
    }
    Ok(())
}

/// Whether a case belongs to the instruction-count gate run in PR CI.
// ponytail: drops only the `.large` variants; narrow further if callgrind runs get slow.
pub fn in_gate(case: &Case) -> bool {
    case.id.rsplit('.').next() != Some("large")
}

/// The oracle's result for one case.
#[derive(Debug, Clone, PartialEq)]
pub struct OracleTiming {
    /// `ok`, `error`, `panic`, `timeout`, `oom` or `killed`.
    pub status: String,
    pub wall_s: f64,
    pub max_rss_bytes: u64,
}

/// Reads an oracle timings file (`tests/bench/oracle-timings.json` by default).
pub fn oracle_timings(path: &Path) -> Result<BTreeMap<String, OracleTiming>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let json: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let cases = json
        .get("cases")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{}: no cases", path.display()))?;
    Ok(cases
        .iter()
        .map(|(id, c)| {
            let timing = OracleTiming {
                status: c["status"].as_str().unwrap_or_default().to_owned(),
                wall_s: c["wall_s"].as_f64().unwrap_or(f64::NAN),
                max_rss_bytes: c["max_rss_bytes"].as_u64().unwrap_or_default(),
            };
            (id.clone(), timing)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_loads() -> Result<(), String> {
        let cases = load_bench()?;
        assert!(cases.len() > 80, "only {} bench cases", cases.len());
        assert!(cases.iter().all(|c| !c.files.is_empty()));
        // Vendored files are mounted for cuenv cases. Those are AGPL-3.0 and only present after
        // `scripts/fetch-cuenv-fixtures.sh`.
        if let Some(chain) = cases.iter().find(|c| c.id == "cuenv/chain-tasks.small") {
            assert!(
                chain
                    .files
                    .iter()
                    .any(|(p, _)| p.starts_with("cue.mod/pkg/github.com/cuenv/cuenv/schema/"))
            );
        }
        assert!(cases.iter().any(|c| !in_gate(c)));
        Ok(())
    }

    #[test]
    fn timings_cover_corpus() -> Result<(), String> {
        let timings = oracle_timings(&bench_dir().join("oracle-timings.json"))?;
        let cases = load_bench()?;
        let missing: Vec<_> = cases
            .iter()
            .filter(|c| !timings.contains_key(&c.id))
            .map(|c| &c.id)
            .collect();
        assert!(
            missing.is_empty(),
            "no oracle timing for {missing:?}; run scripts/bench-oracle.sh"
        );
        Ok(())
    }
}
