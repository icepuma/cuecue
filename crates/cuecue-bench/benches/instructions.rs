//! Instruction counts of exporting each gate case, under callgrind: the PR
//! perf gate (`.github/workflows/perf.yml`). Linux only; needs valgrind and a
//! `gungraun-runner` matching the `gungraun` version.
//!
//! `cargo bench -p cuecue-bench --bench instructions`.

#[cfg(target_os = "linux")]
use {
    cuecue_bench::{Case, load_bench},
    gungraun::{library_benchmark, library_benchmark_group, main},
    std::hint::black_box,
};

#[cfg(target_os = "linux")]
fn gate_cases() -> Vec<Case> {
    load_bench().unwrap_or_else(|e| {
        eprintln!("cuecue-bench: {e}");
        std::process::exit(1)
    })
}

#[cfg(target_os = "linux")]
#[library_benchmark]
#[benches::corpus(iter = gate_cases())]
fn export(case: Case) {
    let _ = black_box(cuecue_bench::export(black_box(&case)));
}

#[cfg(target_os = "linux")]
library_benchmark_group!(name = corpus, benchmarks = export);

#[cfg(target_os = "linux")]
main!(library_benchmark_groups = corpus);

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("cuecue-bench: instruction counts need Linux (valgrind), skipping");
}
