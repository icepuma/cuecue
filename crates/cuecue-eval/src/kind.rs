//! The kind lattice and default-marker algebra.
//!
//! Stand-in for `cuecue-kernels` (same bit layout and API) until that crate is committed; then
//! this module becomes `pub use cuecue_kernels::{Kind, DefaultMode};` plus [`Kind::name`].

use std::ops::{BitAnd, BitOr};

/// A set of basic CUE types, ordered by inclusion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Kind(u16);

impl Kind {
    pub const BOTTOM: Kind = Kind(0);
    pub const NULL: Kind = Kind(1 << 0);
    pub const BOOL: Kind = Kind(1 << 1);
    pub const INT: Kind = Kind(1 << 2);
    pub const FLOAT: Kind = Kind(1 << 3);
    pub const STRING: Kind = Kind(1 << 4);
    pub const BYTES: Kind = Kind(1 << 5);
    pub const FUNC: Kind = Kind(1 << 6);
    pub const LIST: Kind = Kind(1 << 7);
    pub const STRUCT: Kind = Kind(1 << 8);
    pub const NUMBER: Kind = Kind(Self::INT.0 | Self::FLOAT.0);
    pub const SCALAR: Kind = Kind(
        Self::NULL.0
            | Self::BOOL.0
            | Self::NUMBER.0
            | Self::STRING.0
            | Self::BYTES.0
            | Self::FUNC.0,
    );
    pub const COMPOSITE: Kind = Kind(Self::LIST.0 | Self::STRUCT.0);
    pub const TOP: Kind = Kind((1 << 9) - 1);
    /// Everything but `null` (the kind of `!=null`).
    pub const NOT_NULL: Kind = Kind(Self::TOP.0 & !Self::NULL.0);

    pub const fn bits(self) -> u16 {
        self.0
    }

    #[must_use]
    pub fn meet(self, other: Kind) -> Kind {
        Kind(self.0 & other.0)
    }

    #[must_use]
    pub fn join(self, other: Kind) -> Kind {
        Kind(self.0 | other.0)
    }

    /// The kinds of `self` not in `other`.
    #[must_use]
    pub fn minus(self, other: Kind) -> Kind {
        Kind(self.0 & !other.0)
    }

    pub fn leq(self, other: Kind) -> bool {
        self.0 & !other.0 == 0
    }

    pub fn is_bottom(self) -> bool {
        self.0 == 0
    }

    pub fn overlaps(self, other: Kind) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether exactly one basic kind is set (numbers count as one).
    pub fn is_single(self) -> bool {
        self == Kind::NUMBER || self.0.is_power_of_two()
    }

    /// Go's `Kind.String`: `int`, `string`, `number`, `int|string`, ...
    pub fn name(self) -> String {
        if self == Kind::TOP {
            return "_".into();
        }
        if self.is_bottom() {
            return "_|_".into();
        }
        // Like Go's `Kind.String`: bit order, `number` last, parenthesized when multiple.
        let number = self.0 & Kind::NUMBER.0 == Kind::NUMBER.0;
        let rest = if number {
            Kind(self.0 & !Kind::NUMBER.0)
        } else {
            self
        };
        let mut parts = Vec::new();
        for (k, n) in [
            (Kind::NULL, "null"),
            (Kind::BOOL, "bool"),
            (Kind::INT, "int"),
            (Kind::FLOAT, "float"),
            (Kind::STRING, "string"),
            (Kind::BYTES, "bytes"),
            (Kind::FUNC, "func"),
            (Kind::LIST, "list"),
            (Kind::STRUCT, "struct"),
        ] {
            if rest.0 & k.0 != 0 {
                parts.push(n);
            }
        }
        if number {
            parts.push("number");
        }
        if parts.len() > 1 {
            format!("({})", parts.join("|"))
        } else {
            parts.concat()
        }
    }
}

impl BitAnd for Kind {
    type Output = Kind;
    fn bitand(self, rhs: Kind) -> Kind {
        self.meet(rhs)
    }
}

impl BitOr for Kind {
    type Output = Kind;
    fn bitor(self, rhs: Kind) -> Kind {
        self.join(rhs)
    }
}

/// How a disjunct relates to its defaults (spec "Default values"; Go `adt.defaultMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum DefaultMode {
    /// From a disjunction without defaults.
    #[default]
    Maybe,
    /// In the default set.
    Is,
    /// Its disjunction has defaults, and it is not one of them.
    Not,
}

impl DefaultMode {
    /// Spec rules M0 and M1.
    pub fn of_term(disjunction_marked: bool, term_marked: bool) -> DefaultMode {
        match (disjunction_marked, term_marked) {
            (false, _) => DefaultMode::Maybe,
            (true, true) => DefaultMode::Is,
            (true, false) => DefaultMode::Not,
        }
    }

    /// Spec rules U0 to U2: the maximum in `Maybe < Is < Not`.
    #[must_use]
    pub fn unify(self, other: DefaultMode) -> DefaultMode {
        match (self, other) {
            (DefaultMode::Maybe, b) => b,
            (DefaultMode::Is, DefaultMode::Not) | (DefaultMode::Not, _) => DefaultMode::Not,
            (DefaultMode::Is, _) => DefaultMode::Is,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(Kind::INT.name(), "int");
        assert_eq!(Kind::NUMBER.name(), "number");
        assert_eq!((Kind::INT | Kind::STRING).name(), "(int|string)");
        assert_eq!(Kind::TOP.name(), "_");
    }

    #[test]
    fn default_algebra() {
        use DefaultMode::{Is, Maybe, Not};
        assert_eq!(Maybe.unify(Is), Is);
        assert_eq!(Is.unify(Not), Not);
        assert_eq!(Is.unify(Is), Is);
        assert_eq!(DefaultMode::of_term(true, false), Not);
    }
}
