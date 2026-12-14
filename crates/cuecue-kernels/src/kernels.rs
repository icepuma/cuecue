//! Verified scalar kernels of CUE's value lattice.
//!
//! This file is the crate root that anneal verifies (see `../anneal/` and
//! `docs/VERIFICATION.md`). It must stay compilable on its own: no `use`,
//! no attributes on functions, no dependencies, scalars only (anneal
//! Profile v1). Every function here is covered by a Lean theorem.

// ---------------------------------------------------------------------------
// Kind lattice
// ---------------------------------------------------------------------------
//
// A kind is a set of basic CUE types, encoded as a bitmask with the same bit
// layout as Go's `adt.Kind`. Bottom (`_|_`) is the empty set, top (`_`) is
// the set of all nine kinds. The lattice order is set inclusion.

/// `null`.
pub const NULL_KIND: u16 = 1 << 0;
/// `bool`.
pub const BOOL_KIND: u16 = 1 << 1;
/// `int`.
pub const INT_KIND: u16 = 1 << 2;
/// `float`.
pub const FLOAT_KIND: u16 = 1 << 3;
/// `string`.
pub const STRING_KIND: u16 = 1 << 4;
/// `bytes`.
pub const BYTES_KIND: u16 = 1 << 5;
/// Builtin functions and validators.
pub const FUNC_KIND: u16 = 1 << 6;
/// Lists.
pub const LIST_KIND: u16 = 1 << 7;
/// Structs.
pub const STRUCT_KIND: u16 = 1 << 8;
/// `_|_`: no kind.
pub const BOTTOM_KIND: u16 = 0;
/// `number`: `int | float`.
pub const NUMBER_KIND: u16 = INT_KIND | FLOAT_KIND;
/// `_`: every kind.
pub const TOP_KIND: u16 = (1 << 9) - 1;
/// The scalar kinds: null, bool, numbers, string, bytes.
pub const SCALAR_KINDS: u16 =
    NULL_KIND | BOOL_KIND | INT_KIND | FLOAT_KIND | STRING_KIND | BYTES_KIND;
/// Lists and structs.
pub const COMPOSITE_KIND: u16 = LIST_KIND | STRUCT_KIND;

/// Greatest lower bound: the kinds that unification `a & b` may still have.
pub fn kind_meet(a: u16, b: u16) -> u16 {
    a & b
}

/// Least upper bound: the kinds that disjunction `a | b` may have.
pub fn kind_join(a: u16, b: u16) -> u16 {
    a | b
}

/// Subsumption on kinds: every kind in `a` is also in `b`, that is, `a` is its
/// own meet with `b`.
pub fn kind_leq(a: u16, b: u16) -> bool {
    a & b == a
}

// ---------------------------------------------------------------------------
// Default marking
// ---------------------------------------------------------------------------
//
// The kernels below return enum values only by moving an argument or reading a
// constant. Writing `DefaultMode::Is` in a body lowers to an MIR aggregate,
// which anneal admits only in its weaker Profile v2.

/// How a disjunct of an evaluated disjunction relates to its defaults
/// (spec "Default values"; Go `adt.defaultMode`, same order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DefaultMode {
    /// From a disjunction without defaults: no default information (`⟨v⟩`).
    Maybe,
    /// In the default set.
    Is,
    /// Its disjunction has defaults, and it is not one of them.
    Not,
}

const MAYBE: DefaultMode = DefaultMode::Maybe;
const IS: DefaultMode = DefaultMode::Is;
const NOT: DefaultMode = DefaultMode::Not;

/// The mode of one term of a disjunction (spec rules M0 and M1; Go `adt.mode`).
pub fn default_mode(disjunction_marked: bool, term_marked: bool) -> DefaultMode {
    if !disjunction_marked {
        MAYBE
    } else if term_marked {
        IS
    } else {
        NOT
    }
}

/// The mode of the unification of two disjuncts (spec rules U0 to U2; Go
/// `adt.combineDefault`, the maximum in `Maybe < Is < Not`).
pub fn default_unify(a: DefaultMode, b: DefaultMode) -> DefaultMode {
    match a {
        DefaultMode::Maybe => b,
        DefaultMode::Is => match b {
            DefaultMode::Not => b,
            DefaultMode::Maybe | DefaultMode::Is => a,
        },
        DefaultMode::Not => a,
    }
}

/// `default_unify` after forgetting the default information of the sides
/// whose defaults were dropped (spec rule M3; Go `adt.combineDefault2`).
pub fn default_unify_dropping(
    a: DefaultMode,
    b: DefaultMode,
    drop_a: bool,
    drop_b: bool,
) -> DefaultMode {
    let a = if drop_a { MAYBE } else { a };
    let b = if drop_b { MAYBE } else { b };
    default_unify(a, b)
}

// ---------------------------------------------------------------------------
// Field markers
// ---------------------------------------------------------------------------

/// The marker of a field (spec "Field constraints"; the user-visible states
/// of Go's `adt.ArcType`, same order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FieldMarker {
    /// `a: x`, a regular field.
    Regular,
    /// `a!: x`, a required field constraint.
    Required,
    /// `a?: x`, an optional field constraint.
    Optional,
}

/// The marker of a field after unifying two declarations of it: the more
/// specific one, in the order `regular ⊑ required ⊑ optional`.
pub fn field_unify(a: FieldMarker, b: FieldMarker) -> FieldMarker {
    match a {
        FieldMarker::Regular => a,
        FieldMarker::Required => match b {
            FieldMarker::Regular => b,
            FieldMarker::Required | FieldMarker::Optional => a,
        },
        FieldMarker::Optional => b,
    }
}

/// Subsumption on field markers: `{f<a> x} ⊑ {f<b> x}` for every `x`.
pub fn field_leq(a: FieldMarker, b: FieldMarker) -> bool {
    match a {
        FieldMarker::Regular => true,
        FieldMarker::Required => match b {
            FieldMarker::Regular => false,
            FieldMarker::Required | FieldMarker::Optional => true,
        },
        FieldMarker::Optional => match b {
            FieldMarker::Regular | FieldMarker::Required => false,
            FieldMarker::Optional => true,
        },
    }
}
