//! The [`Kind`] lattice: sets of basic CUE types, ordered by inclusion.

use core::ops::{BitAnd, BitOr};

use crate::kernels;

/// A set of basic CUE types (`null`, `bool`, `int`, ...), ordered by
/// inclusion. `&` is the meet, `|` the join.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Kind(u16);

impl Kind {
    pub const BOTTOM: Kind = Kind(kernels::BOTTOM_KIND);
    pub const NULL: Kind = Kind(kernels::NULL_KIND);
    pub const BOOL: Kind = Kind(kernels::BOOL_KIND);
    pub const INT: Kind = Kind(kernels::INT_KIND);
    pub const FLOAT: Kind = Kind(kernels::FLOAT_KIND);
    pub const STRING: Kind = Kind(kernels::STRING_KIND);
    pub const BYTES: Kind = Kind(kernels::BYTES_KIND);
    pub const FUNC: Kind = Kind(kernels::FUNC_KIND);
    pub const LIST: Kind = Kind(kernels::LIST_KIND);
    pub const STRUCT: Kind = Kind(kernels::STRUCT_KIND);
    pub const NUMBER: Kind = Kind(kernels::NUMBER_KIND);
    pub const SCALAR: Kind = Kind(kernels::SCALAR_KINDS);
    pub const COMPOSITE: Kind = Kind(kernels::COMPOSITE_KIND);
    pub const TOP: Kind = Kind(kernels::TOP_KIND);

    /// The kind with these bits, or `None` if a bit outside [`Kind::TOP`] is set.
    pub const fn from_bits(bits: u16) -> Option<Kind> {
        if bits & !kernels::TOP_KIND == 0 {
            Some(Kind(bits))
        } else {
            None
        }
    }

    pub const fn bits(self) -> u16 {
        self.0
    }

    #[must_use]
    pub fn meet(self, other: Kind) -> Kind {
        Kind(kernels::kind_meet(self.0, other.0))
    }

    #[must_use]
    pub fn join(self, other: Kind) -> Kind {
        Kind(kernels::kind_join(self.0, other.0))
    }

    /// `self ⊑ other`.
    pub fn leq(self, other: Kind) -> bool {
        kernels::kind_leq(self.0, other.0)
    }

    pub fn is_bottom(self) -> bool {
        self == Kind::BOTTOM
    }

    /// The kinds have at least one basic type in common.
    pub fn overlaps(self, other: Kind) -> bool {
        !self.meet(other).is_bottom()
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
