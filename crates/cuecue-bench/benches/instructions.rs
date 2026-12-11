//! Instruction counts of exporting each gate case, under callgrind: the PR
//! perf gate (`.github/workflows/perf.yml`). Linux only; needs valgrind and a
//! `gungraun-runner` matching the `gungraun` version.
//!
//! `cargo bench -p cuecue-bench --bench instructions`. Runs no benchmarks while
//! `cuecue_bench::runner()` is None.

#[cfg(target_os = "linux")]
use {
    cuecue_bench::{Case, in_gate, load_bench, runner},
    gungraun::{library_benchmark, library_benchmark_group, main},
    std::hint::black_box,
};

#[cfg(target_os = "linux")]
fn gate_cases() -> Vec<Case> {
    if runner().is_none() {
        return Vec::new();
    }
    load_bench()
        .unwrap_or_else(|e| {
            eprintln!("cuecue-bench: {e}");
            std::process::exit(1)
        })
        .into_iter()
        .filter(in_gate)
        .collect()
}

#[cfg(target_os = "linux")]
#[library_benchmark]
#[benches::corpus(iter = gate_cases())]
fn export(case: Case) {
    if let Some(runner) = runner() {
        let _ = black_box(runner.export(black_box(&case)));
    }
}

#[cfg(target_os = "linux")]
library_benchmark_group!(name = corpus, benchmarks = export);

#[cfg(target_os = "linux")]
main!(library_benchmark_groups = corpus);

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("cuecue-bench: instruction counts need Linux (valgrind), skipping");
}
