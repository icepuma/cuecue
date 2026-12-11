//! Arithmetic contexts: precision, exponent limits, traps and rounding (apd's `Context`).

use crate::condition::{Condition, Res};
use dashu_int::UBig;
use dashu_int::ops::BitTest;
use std::cmp::Ordering;

/// The largest adjusted exponent apd can represent.
pub const MAX_EXPONENT: i32 = 100_000;
/// The smallest adjusted exponent apd can represent.
pub const MIN_EXPONENT: i32 = -MAX_EXPONENT;

/// A rounding mode (apd's `Rounder`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Rounding {
    /// Towards zero (truncate).
    Down,
    /// Half away from zero. apd's default, and so the mode of CUE arithmetic.
    #[default]
    HalfUp,
    /// Half to even.
    HalfEven,
    /// Towards +∞.
    Ceiling,
    /// Towards −∞.
    Floor,
    /// Half towards zero.
    HalfDown,
    /// Away from zero.
    Up,
    /// Away from zero if the last kept digit is 0 or 5.
    ZeroFiveUp,
}

impl Rounding {
    /// Whether to add one to the kept digits `result`, where `half` compares the discarded part
    /// with one half.
    pub(crate) fn should_add_one(self, result: &UBig, neg: bool, half: Ordering) -> bool {
        match self {
            Self::Down => false,
            Self::HalfUp => half.is_ge(),
            Self::HalfEven => half.is_gt() || (half.is_eq() && result.bit(0)),
            Self::Ceiling => !neg,
            Self::Floor => neg,
            Self::HalfDown => half.is_gt(),
            Self::Up => true,
            Self::ZeroFiveUp => {
                let five = UBig::from(5u8);
                (result % &five).is_zero()
            }
        }
    }
}

/// Options for decimal operations, as apd's `Context`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    /// Number of significant digits results are rounded to; zero disables rounding.
    pub precision: u32,
    /// Largest allowed adjusted exponent.
    pub max_exponent: i32,
    /// Smallest allowed adjusted exponent.
    pub min_exponent: i32,
    /// Conditions that turn into errors.
    pub traps: Condition,
    pub rounding: Rounding,
}

impl Context {
    /// apd's `BaseContext`: no rounding, apd's exponent limits and default traps.
    pub const APD_BASE: Self = Self {
        precision: 0,
        max_exponent: MAX_EXPONENT,
        min_exponent: MIN_EXPONENT,
        traps: Condition::DEFAULT_TRAPS,
        rounding: Rounding::HalfUp,
    };

    /// CUE's float context (`internal.BaseContext`): 34 digits, rounding half up.
    pub const BASE: Self = Self::APD_BASE.with_precision(34);

    /// CUE's integer context (`internal.ExactContext`): never rounds.
    pub const EXACT: Self = Self::APD_BASE;

    #[must_use]
    pub const fn with_precision(mut self, precision: u32) -> Self {
        self.precision = precision;
        self
    }

    #[must_use]
    pub const fn with_rounding(mut self, rounding: Rounding) -> Self {
        self.rounding = rounding;
        self
    }

    pub(crate) fn go_error(&self, c: Condition) -> Res {
        if c.is_empty() {
            Ok(c)
        } else {
            c.go_error(self.traps)
        }
    }

    /// The smallest exponent a subnormal result can have.
    pub(crate) fn etiny(&self) -> i32 {
        self.min_exponent - self.precision.cast_signed() + 1
    }
}
