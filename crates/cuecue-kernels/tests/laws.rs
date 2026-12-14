//! Executable copies of the anneal theorems (`anneal/Proof.lean`), checked
//! exhaustively. They run on every platform; the Lean proofs run in CI.

use cuecue_kernels::kernels::{BOTTOM_KIND, TOP_KIND, kind_join, kind_leq, kind_meet};
use cuecue_kernels::{DefaultMode, FieldMarker, Kind};

const MODES: [DefaultMode; 3] = [DefaultMode::Maybe, DefaultMode::Is, DefaultMode::Not];
const MARKERS: [FieldMarker; 3] = [
    FieldMarker::Regular,
    FieldMarker::Required,
    FieldMarker::Optional,
];

/// Every bit is independent, so laws over 3 variables only need the 8
/// possible bit columns; these values cover each column at several bit positions.
fn sample_kinds() -> impl Iterator<Item = u16> + Clone {
    (0..=TOP_KIND)
        .step_by(7)
        .chain([TOP_KIND, 0xFFFF, 0x8000, 0xAAAA, 0x5555])
}

#[test]
fn kind_lattice_pairs_exhaustive() {
    for a in 0..=u16::MAX {
        assert_eq!(kind_meet(a, a), a);
        assert_eq!(kind_join(a, a), a);
        assert_eq!(kind_meet(BOTTOM_KIND, a), BOTTOM_KIND);
        assert_eq!(kind_join(BOTTOM_KIND, a), a);
        assert!(kind_leq(a, a));
        assert!(kind_leq(BOTTOM_KIND, a));
        if a <= TOP_KIND {
            assert_eq!(kind_meet(TOP_KIND, a), a);
            assert_eq!(kind_join(TOP_KIND, a), TOP_KIND);
            assert!(kind_leq(a, TOP_KIND));
        } else {
            assert!(!kind_leq(a, TOP_KIND));
        }
    }
    for a in 0..=TOP_KIND {
        for b in 0..=TOP_KIND {
            assert_eq!(kind_meet(a, b), kind_meet(b, a));
            assert_eq!(kind_join(a, b), kind_join(b, a));
            assert_eq!(kind_meet(a, kind_join(a, b)), a);
            assert_eq!(kind_join(a, kind_meet(a, b)), a);
            assert_eq!(kind_leq(a, b), kind_meet(a, b) == a);
            assert_eq!(kind_leq(a, b), kind_join(a, b) == b);
            if kind_leq(a, b) && kind_leq(b, a) {
                assert_eq!(a, b);
            }
        }
    }
}

#[test]
fn kind_lattice_triples() {
    for a in sample_kinds() {
        for b in sample_kinds() {
            for c in sample_kinds() {
                assert_eq!(kind_meet(a, kind_meet(b, c)), kind_meet(kind_meet(a, b), c));
                assert_eq!(kind_join(a, kind_join(b, c)), kind_join(kind_join(a, b), c));
                if kind_leq(a, b) && kind_leq(b, c) {
                    assert!(kind_leq(a, c));
                }
                assert_eq!(
                    kind_leq(a, kind_meet(b, c)),
                    kind_leq(a, b) && kind_leq(a, c)
                );
            }
        }
    }
}

#[test]
fn default_mode_laws() {
    use DefaultMode::{Is, Maybe, Not};
    // M0/M1.
    let default_mode = DefaultMode::of_term;
    let default_unify = DefaultMode::unify;
    assert_eq!(default_mode(false, false), Maybe);
    assert_eq!(default_mode(false, true), Maybe);
    assert_eq!(default_mode(true, true), Is);
    assert_eq!(default_mode(true, false), Not);
    for a in MODES {
        assert_eq!(default_unify(a, a), a);
        assert_eq!(default_unify(Maybe, a), a);
        assert_eq!(default_unify(Not, a), Not);
        for b in MODES {
            let u = default_unify(a, b);
            assert_eq!(u, default_unify(b, a));
            // U0–U2: in the default set iff both sides are (⟨v⟩ is its own default).
            assert_eq!(u == Not, a == Not || b == Not);
            assert_eq!(u == Maybe, a == Maybe && b == Maybe);
            for c in MODES {
                assert_eq!(default_unify(a, default_unify(b, c)), default_unify(u, c));
            }
            for (da, db) in [(false, false), (false, true), (true, false), (true, true)] {
                let ea = if da { Maybe } else { a };
                let eb = if db { Maybe } else { b };
                assert_eq!(a.unify_dropping(b, da, db), default_unify(ea, eb));
            }
        }
    }
}

#[test]
fn field_marker_laws() {
    use FieldMarker::{Optional, Regular, Required};
    let field_unify = FieldMarker::unify;
    let field_leq = FieldMarker::leq;
    let rank = |m: FieldMarker| match m {
        Regular => 0,
        Required => 1,
        Optional => 2,
    };
    for a in MARKERS {
        assert_eq!(field_unify(a, a), a);
        assert_eq!(field_unify(Optional, a), a);
        assert_eq!(field_unify(Regular, a), Regular);
        assert!(field_leq(Regular, a) && field_leq(a, Optional));
        for b in MARKERS {
            assert_eq!(field_unify(a, b), field_unify(b, a));
            assert_eq!(field_leq(a, b), field_unify(a, b) == a);
            assert_eq!(field_leq(a, b), rank(a) <= rank(b));
            for c in MARKERS {
                assert_eq!(
                    field_unify(a, field_unify(b, c)),
                    field_unify(field_unify(a, b), c)
                );
            }
        }
    }
    // Spec examples: {foo!: int} & {foo?: <1} is required, & {foo: 3} is regular.
    assert_eq!(Required.unify(Optional), Required);
    assert_eq!(Required.unify(Regular), Regular);
}

#[test]
fn kind_wrapper() {
    assert_eq!(Kind::INT | Kind::FLOAT, Kind::NUMBER);
    assert_eq!(Kind::NUMBER & Kind::STRING, Kind::BOTTOM);
    assert!(Kind::INT.leq(Kind::NUMBER));
    assert!(Kind::SCALAR.leq(Kind::TOP) && Kind::COMPOSITE.leq(Kind::TOP));
    assert_eq!(Kind::SCALAR | Kind::COMPOSITE | Kind::FUNC, Kind::TOP);
    assert_eq!(Kind::from_bits(Kind::TOP.bits() + 1), None);
    assert!(Kind::INT.overlaps(Kind::NUMBER) && !Kind::INT.overlaps(Kind::STRING));
}
