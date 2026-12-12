//! Parsing, formatting and arithmetic on typical CUE numbers. The allocation profiler shows that
//! small values do not allocate.

use cuecue_num::{Int, Num, parse_literal};
use divan::{AllocProfiler, Bencher, black_box};

#[global_allocator]
static ALLOC: AllocProfiler = AllocProfiler::system();

fn main() {
    divan::main();
}

const LITERALS: &[&str] = &[
    "42",
    "3.14159",
    "0x1F",
    "1.5Ki",
    "1.234567890123456789012345678901234",
];

fn num(s: &str) -> Num {
    parse_literal(s).unwrap_or_else(|_| Num::int(0))
}

#[divan::bench(args = LITERALS)]
fn parse(s: &str) -> Num {
    num(black_box(s))
}

#[divan::bench(args = LITERALS)]
fn format_json(b: Bencher, s: &str) {
    let n = num(s);
    let mut out = String::with_capacity(64);
    b.bench_local(|| {
        out.clear();
        black_box(&n).write_json(&mut out).unwrap_or(());
        out.len()
    });
}

const PAIRS: &[(&str, &str)] = &[
    ("12345", "678"),
    ("1.5", "2.25"),
    (
        "1.234567890123456789012345678901234",
        "9.876543210987654321098765432109876",
    ),
];

fn pair(p: (&str, &str)) -> (Num, Num) {
    (num(p.0), num(p.1))
}

#[divan::bench(args = PAIRS)]
fn add(b: Bencher, p: (&str, &str)) {
    let (x, y) = pair(p);
    b.bench_local(|| black_box(&x).add(black_box(&y)));
}

#[divan::bench(args = PAIRS)]
fn mul(b: Bencher, p: (&str, &str)) {
    let (x, y) = pair(p);
    b.bench_local(|| black_box(&x).mul(black_box(&y)));
}

#[divan::bench(args = [("1", "3"), ("6.00", "3"), ("4", "2"), ("1.5", "7")])]
fn div(b: Bencher, p: (&str, &str)) {
    let (x, y) = pair(p);
    b.bench_local(|| black_box(&x).quo(black_box(&y)));
}

#[divan::bench(args = PAIRS)]
fn compare(b: Bencher, p: (&str, &str)) {
    let (x, y) = pair(p);
    b.bench_local(|| black_box(&x).compare(black_box(&y)));
}

#[divan::bench]
fn int_add(b: Bencher) {
    let (x, y) = (Int::from(123_456_789_i64), Int::from(987_654_321_i64));
    b.bench_local(|| black_box(&x).add(black_box(&y)));
}
