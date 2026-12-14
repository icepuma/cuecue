//! Wall-clock time and allocations of exporting each bench case.
//!
//! `cargo bench -p cuecue-bench --bench wall [-- FILTER]`.

use std::sync::LazyLock;

use cuecue_bench::{Case, load_bench};
use divan::{AllocProfiler, Bencher, black_box};

#[global_allocator]
static ALLOC: AllocProfiler = AllocProfiler::system();

static CASES: LazyLock<Result<Vec<Case>, String>> = LazyLock::new(load_bench);

fn main() {
    if let Err(e) = &*CASES {
        eprintln!("cuecue-bench: {e}");
        std::process::exit(1);
    }
    divan::main();
}

fn ids() -> impl Iterator<Item = &'static str> {
    CASES.iter().flatten().map(|c| c.id.as_str())
}

#[divan::bench(args = ids(), sample_count = 10)]
fn export(bencher: Bencher, id: &str) {
    let case = CASES
        .iter()
        .flatten()
        .find(|c| c.id == id)
        .expect("registered benchmark");
    bencher.bench_local(|| black_box(cuecue_bench::export(black_box(case))));
}
