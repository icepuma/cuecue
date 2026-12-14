//! CUE numbers, bit-for-bit compatible with Go CUE v0.18.0.
//!
//! Go CUE represents every number as a `github.com/cockroachdb/apd/v3` decimal plus a kind
//! (`int` or `float`). This crate ports the parts of apd that CUE reaches, line by line, so that
//! results agree to the last digit and exponent:
//!
//! - [`Decimal`] is apd's decimal: coefficient, exponent, sign and form (finite, infinite,
//!   NaN). The representation is observable: `6.00 / 3` is `2.00`, `1.0 * 3` is `3.0`.
//! - [`Context`] is apd's context. CUE uses two: [`Context::BASE`] for floats (34 significant
//!   digits, rounding half up, exponents within ±100000, traps on overflow, underflow, division
//!   by zero, ...) and [`Context::EXACT`] for integers (no rounding).
//! - [`Num`] is CUE's number with the kind rules of the operators: `int op int` is an `int` for
//!   `+ - *` and an exact `/`; anything involving a `float` is a `float`; [`Num::int_div`] and
//!   friends implement the `div mod quo rem` builtins (Euclidean and truncated).
//! - [`Int`] is an arbitrary-precision integer with an inline `i64` fast path, used where CUE
//!   needs integer values (`div`, `math.Floor`, list indices).
//! - [`parse_literal`] parses CUE number literals (`0x1F`, `1_000`, `1.5Ki`, `.5e-3`).
//! - [`Num::write_json`] and [`Num::to_cue`] format numbers as `cue export` does for JSON and
//!   for CUE output.
//! - [`math`] has the decimal functions of CUE's `math` package (`Pow`, `Exp`, `Log`, `Floor`,
//!   `Round`, ...).
//!
//! ```
//! use cuecue_num::{parse_literal, Num};
//!
//! let a = parse_literal("1").unwrap();
//! let b = parse_literal("3").unwrap();
//! assert_eq!(a.quo(&b).unwrap().to_json(), "0.3333333333333333333333333333333333");
//! let c = parse_literal("6.00").unwrap();
//! assert_eq!(c.quo(&b).unwrap().to_json(), "2.00");
//! assert_eq!(parse_literal("1e10").unwrap().to_cue(), "1e+10");
//! assert_eq!(Num::int(4).quo(&Num::int(2)).unwrap().to_cue(), "2");
//! ```
//!
//! # Speed
//!
//! Numbers are small and allocation-free in the common case. The coefficient is a
//! [`dashu_int::UBig`], which stores up to 128 bits inline: every float rounded to 34 digits fits.
//! Addition, multiplication and formatting have machine-word fast paths that produce exactly what
//! the general apd algorithm would. [`Int`] keeps an `i64` inline and promotes on overflow.
//!
//! # Why `dashu-int`
//!
//! Big integers are only needed for wide literals, exact integer arithmetic past 64 bits and the
//! intermediate values of 34-digit division and transcendental functions. Among the pure-Rust,
//! permissively licensed libraries, `dashu-int` was the fastest on those workloads (measured with
//! dashu-int 0.4 on Apple M-series: parse of 37 digits 45 ns vs 81 ns for `num-bigint` and 40 ns for `ibig`;
//! a 70-by-31-digit division 73 ns vs 135 ns and 103 ns; squaring a 20000-digit number 112 µs vs
//! 193 µs and 199 µs; formatting 20000 digits 431 µs vs 540 µs and 534 µs), it inlines values
//! below 2^128 so typical decimals never allocate, and it is maintained (`ibig` is its
//! predecessor). `malachite` is faster still on huge operands but LGPL-licensed and heavy.
//!
//! # Floating-point helpers
//!
//! apd seeds `Ln` and sizes `Exp`'s series with `float64` math. Those helpers reproduce Go's
//! portable `math.Log` with the FMA fusions Go 1.27 emits on arm64 (the platform of the pinned
//! `cue` binary); they match it bit for bit on 200 000 sampled inputs. On amd64, Go uses an
//! assembly `Log`, so Go CUE itself can differ there in rare last-digit cases.

pub mod binary;
mod condition;
mod context;
mod decimal;
mod int;
mod literal;
pub mod math;
mod num;

pub use condition::{Condition, NumError};
pub use context::{Context, MAX_EXPONENT, MIN_EXPONENT, Rounding};
pub use decimal::{Decimal, Form};
pub use int::Int;
pub use literal::{NumLit, compile_literal, parse_literal, scan_literal};
pub use num::{Num, NumKind};
