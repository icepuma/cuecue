//! Hot paths of the text packages: strings.Split/Contains and cached regexp matching.

use cuecue_stdlib::text::{regexp, strings};
use divan::black_box;

fn main() {
    divan::main();
}

const SIZES: &[usize] = &[16, 1024, 65536];

fn csv(n: usize) -> String {
    "alpha,beta,gamma,delta,".repeat(n / 23 + 1)[..n].to_owned()
}

#[divan::bench(args = SIZES)]
fn split(b: divan::Bencher, n: usize) {
    let s = csv(n);
    b.counter(divan::counter::BytesCount::new(n))
        .bench(|| strings::split(black_box(&s), black_box(",")).len());
}

#[divan::bench(args = SIZES)]
fn contains_miss(b: divan::Bencher, n: usize) {
    let s = csv(n);
    b.counter(divan::counter::BytesCount::new(n))
        .bench(|| strings::contains(black_box(&s), black_box("epsilon")));
}

#[divan::bench(args = SIZES)]
fn regexp_match(b: divan::Bencher, n: usize) {
    let s = csv(n);
    b.counter(divan::counter::BytesCount::new(n))
        .bench(|| regexp::match_(black_box(r"(?i)eps\w+on"), black_box(&s)));
}

#[divan::bench]
fn regexp_find_all_submatch() -> usize {
    regexp::find_all_submatch(
        r"(\w+)@(\w+)\.com",
        black_box("a@b.com c@d.com e@f.com"),
        -1,
    )
    .map_or(0, |v| v.len())
}
