//! Runs the conformance corpus against cuecue with a ratchet on
//! `tests/conformance/baseline.txt` (case IDs, plus `ID msg` for exact diagnostics).
//! `CUECUE_BLESS=1` rewrites the baseline.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;

use cuecue_conformance::{Case, Runner, corpus_dir, load_corpus, run_corpus};

/// cuecue through its embedding API.
struct Cuecue;

impl Runner for Cuecue {
    fn export(&self, case: &Case) -> Result<Vec<serde_json::Value>, String> {
        export(case)
    }
}

fn export(case: &Case) -> Result<Vec<serde_json::Value>, String> {
    if std::env::var_os("CUECUE_TRACE").is_some() {
        eprintln!("case {}", case.id);
    }
    let mut positional = Vec::new();
    let mut tags = Vec::new();
    let mut opts = cuecue::ArgOptions::default();
    let mut args = case.args.iter();
    while let Some(a) = args.next() {
        if !a.starts_with('-') || a == "-" {
            positional.push(a.clone());
            continue;
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) => (f, Some(v.to_owned())),
            None => (a.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next().cloned())
                .unwrap_or_default()
        };
        let on = |v: &Option<String>| v.as_deref().is_none_or(|v| v == "true");
        match flag {
            "-e" | "--expression" => opts.exprs.push(value()),
            "-t" | "--inject" => tags.push(value()),
            "-d" | "--schema" => opts.schema.push(value()),
            "-l" | "--path" => opts.data.path.push(value()),
            "-p" | "--package" => {
                opts.package = Some(value());
                opts.schema_package.clone_from(&opts.package);
            }
            "--list" => opts.data.list = on(&inline),
            "--with-context" => opts.data.with_context = on(&inline),
            "--merge" => opts.split = !on(&inline),
            _ => return Err(format!("unsupported flag {a}")),
        }
    }
    let fs: cuecue::MemFs = case.files.iter().cloned().collect();
    let mut config = cuecue::LoadConfig::new("").with_tags(tags);
    config.embed_decoder = Some(cuecue_schema::embed_decoder());
    let loader = cuecue::Loader::with_config(&fs, config);
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_interpreter(cuecue_schema::interpreter());
    let built = ctx
        .load_instances(&loader, &positional, &opts)
        .map_err(|mut e| {
            e.sanitize(std::path::Path::new("/"));
            e.to_string()
        })?;
    let mut out = Vec::new();
    for s in built.values {
        // `cue` prints errors sanitized (Go's `errors.Sanitize`).
        let mut e = ctx.export(s.value).map_err(|mut e| {
            e.sanitize(std::path::Path::new("/"));
            e.to_string()
        })?;
        for l in s.placement.into_iter().rev() {
            e = cuecue::Exported::Struct(vec![(l, e)]);
        }
        let json = e.to_json();
        out.push(serde_json::from_str(&json).map_err(|e| format!("bad json {json}: {e}"))?);
    }
    Ok(out)
}

#[test]
fn corpus() -> Result<(), String> {
    let dir = corpus_dir();
    let cases = load_corpus(&dir)?;
    assert!(!cases.is_empty(), "no cases under {}", dir.display());

    let report = run_corpus(&Cuecue, &cases);
    assert!(
        report.suites.values().all(|s| s.skip == 0),
        "missing oracle expectations"
    );
    println!("{}", report.table());
    if let Some(path) = std::env::var_os("CUECUE_FAILURES") {
        let mut text = String::new();
        for (id, why) in &report.failures {
            let _ = writeln!(text, "=== {id}\n{why}");
        }
        for (id, want, got) in &report.message_diffs {
            let _ = writeln!(text, "=== {id} msg\n--- want\n{want}\n--- got\n{got}");
        }
        fs::write(path, text).map_err(|e| format!("failures: {e}"))?;
    }

    let baseline_path = dir.join("baseline.txt");
    let baseline: BTreeSet<String> = fs::read_to_string(&baseline_path)
        .map_err(|e| e.to_string())?
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect();

    let mut passing = report.passing;
    passing.extend(
        report
            .matching_messages
            .iter()
            .map(|id| format!("{id} msg")),
    );
    for id in passing.difference(&baseline) {
        println!("newly passing: {id}");
    }
    let regressed: Vec<_> = baseline.difference(&passing).collect();
    if regressed.is_empty() && std::env::var_os("CUECUE_BLESS").is_some_and(|v| v == "1") {
        let mut text = String::from("# Passing conformance cases. Rewrite with CUECUE_BLESS=1.\n");
        for id in &passing {
            text.push_str(id);
            text.push('\n');
        }
        return fs::write(&baseline_path, text).map_err(|e| format!("bless: {e}"));
    }
    for id in &regressed {
        if let Some(case) = id.strip_suffix(" msg")
            && let Some((_, want, got)) = report
                .message_diffs
                .iter()
                .find(|(name, _, _)| name == case)
        {
            println!("REGRESSED {id}\n--- want\n{want}\n--- got\n{got}");
            continue;
        }
        let why = report
            .failures
            .iter()
            .find(|(f, _)| f == *id)
            .map_or("skipped or missing", |(_, w)| w.as_str());
        println!("REGRESSED {id}: {why}");
    }
    if regressed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} baseline cases regressed", regressed.len()))
    }
}
