//! Field markers: regular, required (`!`) and optional (`?`).

use crate::kernels::{self, FieldMarker};

impl FieldMarker {
    /// The marker after unifying two declarations of a field: the more specific one.
    #[must_use]
    pub fn unify(self, other: FieldMarker) -> FieldMarker {
        kernels::field_unify(self, other)
    }

    /// `{f<self> x} ⊑ {f<other> x}`: `regular ⊑ required ⊑ optional`.
    pub fn leq(self, other: FieldMarker) -> bool {
        kernels::field_leq(self, other)
    }
}
