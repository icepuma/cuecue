//! Structural equality of concrete values (Go's `adt.Equal` with `RegularOnly`).

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, Val};

/// Whether two values are equal. Numbers compare by value (`1 == 1.0`); structs compare their
/// regular fields regardless of order. Erroneous values are never equal.
pub(crate) fn equal(c: &mut Call<'_>, a: &Val, b: &Val) -> bool {
    let (ka, kb) = (c.kind_of(a), c.kind_of(b));
    if ka.is_bottom() || kb.is_bottom() {
        return false;
    }
    if ka != kb && !(ka.leq(Kind::NUMBER) && kb.leq(Kind::NUMBER)) {
        return false;
    }
    if ka == Kind::LIST {
        let (Ok(x), Ok(y)) = (c.as_list(a), c.as_list(b)) else {
            return false;
        };
        return x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| equal(c, p, q));
    }
    if ka == Kind::STRUCT {
        let (Ok(x), Ok(y)) = (c.as_fields(a), c.as_fields(b)) else {
            return false;
        };
        return x.len() == y.len()
            && x.iter().all(|(k, p)| {
                y.iter()
                    .find(|(l, _)| l == k)
                    .is_some_and(|(_, q)| equal(c, p, q))
            });
    }
    let (ca, cb) = (c.is_concrete(a), c.is_concrete(b));
    if !ka.is_single() || !ca || !cb {
        // ponytail: non-concrete values (`int`, `>1`, `_`) compare by their printed form, as Go
        // compares them structurally; exact for kinds and bounds.
        return !ca && !cb && c.format(a) == c.format(b);
    }
    if ka.leq(Kind::NUMBER) {
        return match (c.as_num(a), c.as_num(b)) {
            (Ok(x), Ok(y)) => x.compare(&y).is_eq(),
            _ => false,
        };
    }
    match ka {
        Kind::NULL => true,
        Kind::BOOL => c.as_bool(a).ok() == c.as_bool(b).ok(),
        Kind::STRING => c.as_string(a).ok() == c.as_string(b).ok(),
        Kind::BYTES => c.as_bytes(a).ok() == c.as_bytes(b).ok(),
        _ => false,
    }
}
