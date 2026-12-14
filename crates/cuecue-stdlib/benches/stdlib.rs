//! Hot paths of the byte-oriented packages: base64, sha256 and IP parsing.

use cuecue_stdlib::crypto::sha256;
use cuecue_stdlib::encoding::base64;
use cuecue_stdlib::net::parse_addr;
use divan::black_box;

fn main() {
    divan::main();
}

const SIZES: &[usize] = &[16, 1024, 65536];

fn data(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| u8::try_from(i * 31 % 251).unwrap_or(0))
        .collect()
}

#[divan::bench(args = SIZES)]
fn base64_encode(b: divan::Bencher, n: usize) {
    let d = data(n);
    b.counter(divan::counter::BytesCount::new(n))
        .bench(|| base64::encode(black_box(&d)));
}

#[divan::bench(args = SIZES)]
fn base64_decode(b: divan::Bencher, n: usize) {
    let e = base64::encode(&data(n));
    b.counter(divan::counter::BytesCount::new(n))
        .bench(|| base64::decode(black_box(e.as_bytes())));
}

#[divan::bench(args = SIZES)]
fn sha256_sum(b: divan::Bencher, n: usize) {
    let d = data(n);
    b.counter(divan::counter::BytesCount::new(n))
        .bench(|| sha256::sum256(black_box(&d)));
}

#[divan::bench(args = ["127.0.0.1", "2001:db8::68", "::ffff:192.168.1.1", "fe80::1%eth0"])]
fn ip_parse(s: &str) -> bool {
    parse_addr(black_box(s.as_bytes())).is_ok()
}
