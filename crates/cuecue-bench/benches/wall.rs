//! Wall-clock time and allocations of exporting each bench case.
//!
//! `cargo bench -p cuecue-bench --bench wall [-- FILTER]`. Skipped while
//! `cuecue_bench::runner()` is None.

use std::sync::LazyLock;

use cuecue_bench::{Case, load_bench, runner};
use divan::{AllocProfiler, Bencher, black_box};

#[global_allocator]
static ALLOC: AllocProfiler = AllocProfiler::system();

static CASES: LazyLock<Result<Vec<Case>, String>> = LazyLock::new(load_bench);

fn main() {
    if let Err(e) = &*CASES {
        eprintln!("cuecue-bench: {e}");
        std::process::exit(1);
    }
    if runner().is_none() {
        eprintln!("cuecue-bench: no runner yet, skipping");
        return;
    }
    divan::main();
}

fn ids() -> impl Iterator<Item = &'static str> {
    CASES.iter().flatten().map(|c| c.id.as_str())
}

#[divan::bench(args = ids(), sample_count = 10)]
fn export(bencher: Bencher, id: &str) {
    let (Some(runner), Some(case)) = (runner(), CASES.iter().flatten().find(|c| c.id == id)) else {
        return;
    };
    bencher.bench_local(|| black_box(runner.export(black_box(case))));
}
