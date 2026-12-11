//! Wall-clock comparison with the oracle, as a Markdown table (the nightly
//! job summary).
//!
//! Usage: `cargo run --release -p cuecue-bench -- [ORACLE_TIMINGS.json]`
//! (default `tests/bench/oracle-timings.json`).

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use cuecue_bench::{bench_dir, load_bench, oracle_timings, runner};

const RUNS: u32 = 3;

fn main() -> ExitCode {
    match run() {
        Ok(table) => {
            print!("{table}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("cuecue-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<String, String> {
    let path = std::env::args_os()
        .nth(1)
        .map_or_else(|| bench_dir().join("oracle-timings.json"), PathBuf::from);
    let oracle = oracle_timings(&path)?;
    let Some(runner) = runner() else {
        return Ok("No cuecue runner yet: nothing to compare.\n".into());
    };
    let mut out =
        String::from("| case | cue | cue RSS MiB | cuecue | speedup |\n|---|---|---|---|---|\n");
    for case in load_bench()? {
        let mut best = Duration::MAX;
        let mut failed = false;
        for _ in 0..RUNS {
            let start = Instant::now();
            failed |= runner.export(&case).is_err();
            best = best.min(start.elapsed());
        }
        let ours = best.as_secs_f64();
        let (cue, rss, speedup) = match oracle.get(&case.id) {
            Some(t) if matches!(t.status.as_str(), "ok" | "error") => (
                format!("{:.3}s", t.wall_s),
                t.max_rss_bytes >> 20,
                format!("{:.1}x", t.wall_s / ours),
            ),
            Some(t) => (t.status.clone(), t.max_rss_bytes >> 20, "n/a".into()),
            None => ("?".into(), 0, "n/a".into()),
        };
        let mark = if failed { " (error)" } else { "" };
        let _ = writeln!(
            out,
            "| {} | {cue} | {rss} | {ours:.3}s{mark} | {speedup} |",
            case.id
        );
    }
    Ok(out)
}
