//! The field order of merged literals in def mode (Go's `export.sortArcs`, which def still
//! uses instead of the toposort of evaluated values).

use std::collections::HashMap;

use crate::label::Label;

/// Go's `sortArcs`, a variant of Kahn's algorithm over the field lists of the merged literals
/// (`fronts`): the rank of each field, the highest first. Its quirks are kept: a field is
/// released only while more than one remains in its list, so a last field waits for the
/// cycle breaker.
pub(super) fn sort_arcs(mut fronts: Vec<&[Label]>) -> HashMap<Label, i64> {
    let mut counts: HashMap<Label, i64> = HashMap::new();
    for a in &fronts {
        for &f in a.iter().skip(1) {
            *counts.entry(f).or_default() += 1;
        }
    }
    let mut index = -1;
    'outer: loop {
        for a in &mut fronts {
            let Some(&f) = a.first() else { continue };
            let n = counts.get(&f).copied().unwrap_or(0);
            if n > 0 {
                continue;
            }
            *a = &a[1..];
            if a.len() > 1
                && let Some(c) = counts.get_mut(&a[0])
                && *c > 0
            {
                *c -= 1;
            }
            if n == 0 {
                counts.insert(f, index);
                index -= 1;
            }
            continue 'outer;
        }
        for a in &fronts {
            if let Some(&f) = a.first() {
                counts.insert(f, 0);
                continue 'outer;
            }
        }
        return counts;
    }
}

#[cfg(test)]
mod tests {
    use super::sort_arcs;
    use crate::label::Label;

    /// `b: {x, z}` and `b: y`: `z` waits for the cycle breaker, so `y` comes before it.
    #[test]
    fn last_field_waits() {
        let (x, y, z) = (Label::index(1), Label::index(2), Label::index(3));
        let m = sort_arcs(vec![&[x, z], &[y]]);
        assert!(m[&x] > m[&y] && m[&y] > m[&z]);
    }
}
