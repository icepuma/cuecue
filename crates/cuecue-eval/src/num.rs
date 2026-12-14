//! Number facade over `cuecue-num` (apd-compatible decimals with CUE's kind rules).

pub use cuecue_num::{Num, NumError, NumKind, compile_literal, parse_literal};

use crate::kind::Kind;

/// The value of an `int` as `i64`, if it fits.
pub(crate) fn to_i64(n: &Num) -> Option<i64> {
    n.to_int().and_then(|i| i.to_i64())
}

/// The kind of a number.
pub(crate) fn kind(n: &Num) -> Kind {
    match n.kind() {
        NumKind::Int => Kind::INT,
        NumKind::Float => Kind::FLOAT,
    }
}
