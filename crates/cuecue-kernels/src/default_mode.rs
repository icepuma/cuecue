//! Default marking of disjuncts (spec "Default values").

use crate::kernels::{self, DefaultMode};

impl DefaultMode {
    /// The mode of a term of a disjunction (spec rules M0 and M1).
    pub fn of_term(disjunction_marked: bool, term_marked: bool) -> DefaultMode {
        kernels::default_mode(disjunction_marked, term_marked)
    }

    /// The mode of the unification of two disjuncts (spec rules U0 to U2).
    #[must_use]
    pub fn unify(self, other: DefaultMode) -> DefaultMode {
        kernels::default_unify(self, other)
    }

    /// [`DefaultMode::unify`] after stripping the defaults of the dropped sides (rule M3).
    #[must_use]
    pub fn unify_dropping(
        self,
        other: DefaultMode,
        drop_self: bool,
        drop_other: bool,
    ) -> DefaultMode {
        kernels::default_unify_dropping(self, other, drop_self, drop_other)
    }
}
