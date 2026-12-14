//! The `list` package's equality: Go's `adt.Equal`, done by the evaluator.

use cuecue_eval::builtin::Call;
use cuecue_eval::{Runtime, VertexId};

fn elements(rt: &mut Runtime, list: VertexId) -> Vec<VertexId> {
    rt.fields(list).into_iter().map(|f| f.value).collect()
}

/// `list.Contains`: whether an element of argument 0 `Value.Equals` argument 1.
pub(crate) fn contains(c: &mut Call<'_>) -> bool {
    c.with_runtime(|rt, args| {
        elements(rt, args[0])
            .into_iter()
            .any(|e| rt.equals(e, args[1]))
    })
}

/// The pairs `(i, j)`, `i < j`, of elements of argument 0 that are equal under Go's
/// `adt.Equal(…, RegularOnly)`, in `UniqueItems`' loop order; and for each element whether it
/// has a default (Go's `Value.Value` then drops it, so its `Kind` is not concrete).
pub(crate) fn equal_pairs(c: &mut Call<'_>) -> (Vec<(usize, usize)>, Vec<bool>) {
    c.with_runtime(|rt, args| {
        let l = elements(rt, args[0]);
        let mut pairs = Vec::new();
        for i in 0..l.len() {
            for j in i + 1..l.len() {
                if rt.equals_regular(l[i], l[j]) {
                    pairs.push((i, j));
                }
            }
        }
        let defaults = l.iter().map(|&e| rt.default(e).is_some()).collect();
        (pairs, defaults)
    })
}
