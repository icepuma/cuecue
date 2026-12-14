//! Conditions raised by decimal operations (apd's `Condition`) and the error they turn into.

use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign, Not};

/// A set of conditions raised by a decimal operation, as in the General Decimal Arithmetic
/// specification. Bit order matches apd, which fixes the order of names in error messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Condition(u32);

impl Condition {
    /// An exponent went beyond apd's representable range (`MAX_EXPONENT`).
    pub const SYSTEM_OVERFLOW: Self = Self(1);
    /// An exponent went below apd's representable range (`MIN_EXPONENT`).
    pub const SYSTEM_UNDERFLOW: Self = Self(1 << 1);
    pub const OVERFLOW: Self = Self(1 << 2);
    pub const UNDERFLOW: Self = Self(1 << 3);
    pub const INEXACT: Self = Self(1 << 4);
    pub const SUBNORMAL: Self = Self(1 << 5);
    pub const ROUNDED: Self = Self(1 << 6);
    pub const DIVISION_UNDEFINED: Self = Self(1 << 7);
    pub const DIVISION_BY_ZERO: Self = Self(1 << 8);
    pub const DIVISION_IMPOSSIBLE: Self = Self(1 << 9);
    pub const INVALID_OPERATION: Self = Self(1 << 10);
    pub const CLAMPED: Self = Self(1 << 11);

    /// The empty set.
    pub const NONE: Self = Self(0);

    /// apd's `DefaultTraps`, which every CUE context uses.
    pub const DEFAULT_TRAPS: Self = Self(
        Self::SYSTEM_OVERFLOW.0
            | Self::SYSTEM_UNDERFLOW.0
            | Self::OVERFLOW.0
            | Self::UNDERFLOW.0
            | Self::SUBNORMAL.0
            | Self::DIVISION_UNDEFINED.0
            | Self::DIVISION_BY_ZERO.0
            | Self::DIVISION_IMPOSSIBLE.0
            | Self::INVALID_OPERATION.0,
    );

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn inexact(self) -> bool {
        self.intersects(Self::INEXACT)
    }

    /// apd's `GoError`: the error these conditions raise under `traps`, if any.
    pub(crate) fn go_error(self, traps: Self) -> Result<Self, NumError> {
        if self.intersects(Self::SYSTEM_OVERFLOW | Self::SYSTEM_UNDERFLOW) {
            return Err(NumError::ExponentOutOfRange);
        }
        let t = self & traps;
        if t.is_empty() {
            Ok(self)
        } else {
            Err(NumError::Trap(t))
        }
    }

    /// apd's `negateOverflowFlags`.
    pub(crate) fn negate_overflow(mut self) -> Self {
        if self.intersects(Self::OVERFLOW) {
            self = (self | Self::UNDERFLOW | Self::SUBNORMAL) & !Self::OVERFLOW;
        }
        if self.intersects(Self::SYSTEM_OVERFLOW) {
            self = (self | Self::SYSTEM_UNDERFLOW) & !Self::SYSTEM_OVERFLOW;
        }
        self
    }
}

impl BitOr for Condition {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Condition {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Condition {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl Not for Condition {
    type Output = Self;
    fn not(self) -> Self {
        Self(!self.0)
    }
}

impl fmt::Display for Condition {
    /// The condition names joined by `", "`, exactly as apd's `Condition.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NAMES: [&str; 12] = [
            "",
            "",
            "overflow",
            "underflow",
            "inexact",
            "subnormal",
            "rounded",
            "division undefined",
            "division by zero",
            "division impossible",
            "invalid operation",
            "clamped",
        ];
        let mut first = true;
        for (i, name) in NAMES.iter().enumerate() {
            if self.0 & (1 << i) == 0 || name.is_empty() {
                continue;
            }
            if !first {
                f.write_str(", ")?;
            }
            first = false;
            f.write_str(name)?;
        }
        Ok(())
    }
}

/// An error from a numeric operation or literal. `Display` gives the same text as Go CUE (and apd)
/// for the same failure, without the evaluator's prefix such as `failed arithmetic: `.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NumError {
    /// Trapped conditions, e.g. `division by zero`.
    Trap(Condition),
    /// `exponent out of range`.
    ExponentOutOfRange,
    /// Any other failure, with Go's message.
    Message(Box<str>),
}

impl NumError {
    pub(crate) fn msg(s: impl Into<Box<str>>) -> Self {
        Self::Message(s.into())
    }
}

impl fmt::Display for NumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Trap(c) => c.fmt(f),
            Self::ExponentOutOfRange => f.write_str("exponent out of range"),
            Self::Message(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for NumError {}

/// The result of an apd operation: the raised conditions, or the error they trapped.
pub(crate) type Res<T = Condition> = Result<T, NumError>;
