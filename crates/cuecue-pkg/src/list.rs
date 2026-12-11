//! `list`: structural list operations, implemented on [`Val`] directly.

use std::cmp::Ordering;

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_num::Num;

use crate::arg::{fail, nums, scalar_text, string_args, string_list};
use crate::equal::equal;

type R = Result<Val, CallError>;

const L: Kind = Kind::LIST;
const I: Kind = Kind::INT;
const N: Kind = Kind::NUMBER;
const T: Kind = Kind::TOP;

/// `adt.MaxRepeatCount`.
const MAX_REPEAT_COUNT: i64 = 1_000_000;

const SORT_CUE: &str = "
Comparer: {
	T:    _
	x:    T
	y:    T
	less: bool
}
Ascending: {
	Comparer
	T:    number | string
	x:    T
	y:    T
	less: x < y
}
Descending: {
	Comparer
	T:    number | string
	x:    T
	y:    T
	less: x > y
}
";

pub fn package() -> Package {
    Package::new("list")
        .func("Drop", &[L, I], L, drop)
        .func("FlattenN", &[T, I], L, flatten_n)
        .func("Repeat", &[L, I], L, repeat)
        .func("Concat", &[L], L, concat)
        .func("Take", &[L, I], L, take)
        .func("Slice", &[L, I, I], L, slice)
        .func("Reverse", &[L], L, |c| {
            let mut l = c.list(0)?;
            l.reverse();
            Ok(c.make_list(l))
        })
        .validator("MinItems", &[L, I], min_items)
        .validator("MaxItems", &[L, I], max_items)
        .validator("UniqueItems", &[L], unique_items)
        .validator("Contains", &[L, T], |c| {
            let l = c.list(0)?;
            let v = c.arg(1);
            Ok(Val::bool(l.iter().any(|e| equal(c, e, &v))))
        })
        .raw_validator("MatchN", &[L, T, T], match_n)
        .func("Avg", &[L], N, avg)
        .func("Max", &[L], N, |c| extreme(c, Ordering::Less))
        .func("Min", &[L], N, |c| extreme(c, Ordering::Greater))
        .func("Product", &[L], N, product)
        .func("Range", &[N, N, N], L, range)
        .func("Sum", &[L], N, |c| sum(c).map(Val::num))
        // The comparator is a schema (`{x: _, y: _, ...}`), so these take raw arguments.
        .raw_func("Sort", &[L, T], L, sort)
        .raw_func("SortStable", &[L, T], L, sort)
        .func("SortStrings", &[L], L, |c| {
            let mut l = string_args(c, 0)?;
            l.sort_unstable();
            Ok(string_list(c, &l))
        })
        .raw_validator("IsSorted", &[L, T], is_sorted)
        .validator("IsSortedStrings", &[L], |c| {
            let l = string_args(c, 0)?;
            Ok(Val::bool(l.is_sorted()))
        })
        .cue(SORT_CUE)
}

fn index(n: i64, len: usize) -> Result<usize, CallError> {
    if n < 0 {
        return Err(CallError::new("negative index"));
    }
    Ok(usize::try_from(n).unwrap_or(usize::MAX).min(len))
}

fn drop(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    let n = index(c.int(1)?, l.len())?;
    Ok(c.make_list(l[n..].to_vec()))
}

fn take(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    let n = index(c.int(1)?, l.len())?;
    Ok(c.make_list(l[..n].to_vec()))
}

fn slice(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    let (i, j) = (c.int(1)?, c.int(2)?);
    if i < 0 {
        return Err(CallError::new("negative index"));
    }
    if i > j {
        return Err(CallError::new(format!("invalid index: {i} > {j}")));
    }
    let len = i64::try_from(l.len()).unwrap_or(i64::MAX);
    if i > len || j > len {
        return Err(CallError::new("slice bounds out of range"));
    }
    let (i, j) = (index(i, l.len())?, index(j, l.len())?);
    Ok(c.make_list(l[i..j].to_vec()))
}

fn repeat(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    let n = c.int(1)?;
    if n < 0 {
        return Err(CallError::new("negative count"));
    }
    if n > MAX_REPEAT_COUNT {
        return Err(CallError::new(format!(
            "count {n} exceeds limit of {MAX_REPEAT_COUNT}"
        )));
    }
    let n = usize::try_from(n).unwrap_or(0);
    let out = (0..n).flat_map(|_| l.iter().cloned()).collect();
    Ok(c.make_list(out))
}

/// The elements of a list, with Go's `cue.Value.List` error message.
fn list_of(c: &mut Call<'_>, v: &Val) -> Result<Vec<Val>, CallError> {
    c.as_list(v).map_err(|mut e| {
        if let Some(rest) = e.msg.strip_prefix("cannot use ") {
            e.msg = format!("cannot use value {rest}");
        }
        e
    })
}

fn concat(c: &mut Call<'_>) -> R {
    let mut out = Vec::new();
    for e in c.list(0)? {
        out.extend(list_of(c, &e)?);
    }
    Ok(c.make_list(out))
}

fn flatten_n(c: &mut Call<'_>) -> R {
    fn go(c: &mut Call<'_>, v: &Val, depth: i64, out: &mut Vec<Val>) -> Result<(), CallError> {
        for e in list_of(c, v)? {
            if depth != 0 && c.kind_of(&e) == Kind::LIST {
                go(c, &e, depth - 1, out)?;
            } else {
                out.push(e);
            }
        }
        Ok(())
    }
    let v = c.arg(0);
    let depth = c.int(1)?;
    let mut out = Vec::new();
    go(c, &v, depth, &mut out)?;
    Ok(c.make_list(out))
}

fn min_items(c: &mut Call<'_>) -> R {
    let n = c.list(0)?.len();
    let min = c.int(1)?;
    let n = i64::try_from(n).unwrap_or(i64::MAX);
    if n >= min {
        return Ok(Val::bool(true));
    }
    fail(c, || format!("len(list) < MinItems({min}) ({n} < {min})"))
}

fn max_items(c: &mut Call<'_>) -> R {
    let n = c.list(0)?.len();
    let max = c.int(1)?;
    let n = i64::try_from(n).unwrap_or(i64::MAX);
    if n <= max {
        return Ok(Val::bool(true));
    }
    fail(c, || format!("len(list) > MaxItems({max}) ({n} > {max})"))
}

fn unique_items(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    for i in 0..l.len() {
        for j in i + 1..l.len() {
            if equal(c, &l[i], &l[j]) {
                if !c.in_validator() {
                    return Ok(Val::bool(false));
                }
                let k = c.kind_of(&l[i]);
                let msg = if k == Kind::LIST || k == Kind::STRUCT {
                    format!("equal values at position {i} and {j}")
                } else {
                    format!("equal value ({}) at position {i} and {j}", c.format(&l[i]))
                };
                return fail(c, || msg);
            }
        }
    }
    Ok(Val::bool(true))
}

/// Whether a value is free of errors and concrete all the way down (`Validate(Final)`).
pub(crate) fn valid_final(c: &mut Call<'_>, v: &Val) -> bool {
    let k = c.kind_of(v);
    if k.is_bottom() {
        return false;
    }
    if k == Kind::LIST {
        return c
            .as_list(v)
            .is_ok_and(|l| l.iter().all(|e| valid_final(c, e)));
    }
    if k == Kind::STRUCT {
        return c
            .as_fields(v)
            .is_ok_and(|f| f.iter().all(|(_, e)| valid_final(c, e)));
    }
    c.is_concrete(v)
}

fn match_n(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    let n = c.arg(1);
    let m = c.arg(2);
    let mut count = 0i64;
    for e in l {
        let u = c.unify(vec![m.clone(), e]);
        if valid_final(c, &u) {
            count += 1;
        }
    }
    let u = c.unify(vec![n.clone(), Val::int(count)]);
    if !c.kind_of(&u).is_bottom() {
        return Ok(Val::bool(true));
    }
    let (m, n) = (c.format(&m), c.format(&n));
    fail(c, || format!("{m} matches {count} list items, want {n}"))
}

fn sum(c: &mut Call<'_>) -> Result<Num, CallError> {
    let mut acc = Num::int(0);
    for x in nums(c, 0)? {
        acc = acc.add(&x).map_err(|e| CallError::new(e.to_string()))?;
    }
    Ok(acc)
}

fn avg(c: &mut Call<'_>) -> R {
    let n = c.list(0)?.len();
    if n == 0 {
        return Err(CallError::new("empty list"));
    }
    let s = sum(c)?;
    let n = Num::int(i64::try_from(n).unwrap_or(i64::MAX));
    s.quo(&n)
        .map(Val::num)
        .map_err(|e| CallError::new(e.to_string()))
}

/// `Max` (replace when the current is `Less`) and `Min` (when `Greater`).
fn extreme(c: &mut Call<'_>, replace: Ordering) -> R {
    let xs = nums(c, 0)?;
    let mut it = xs.into_iter();
    let Some(mut best) = it.next() else {
        return Err(CallError::new("empty list"));
    };
    for x in it {
        if best.compare(&x) == replace {
            best = x;
        }
    }
    Ok(Val::num(best))
}

fn product(c: &mut Call<'_>) -> R {
    let mut acc = Num::int(1);
    for x in nums(c, 0)? {
        acc = acc.mul(&x).map_err(|e| CallError::new(e.to_string()))?;
    }
    Ok(Val::num(acc))
}

fn range(c: &mut Call<'_>) -> R {
    let (start, limit, step) = (c.num(0)?, c.num(1)?, c.num(2)?);
    let neg = step.value().is_negative();
    if step.value().is_zero() {
        return Err(CallError::new("step must be non zero"));
    }
    if !neg && start.compare(&limit) == Ordering::Greater {
        return Err(CallError::new(
            "end must be greater than start when step is positive",
        ));
    }
    if neg && start.compare(&limit) == Ordering::Less {
        return Err(CallError::new(
            "end must be less than start when step is negative",
        ));
    }
    let mut out = Vec::new();
    let mut cur = start;
    loop {
        let o = cur.compare(&limit);
        if (!neg && o != Ordering::Less) || (neg && o != Ordering::Greater) {
            break;
        }
        let next = cur.add(&step).map_err(|e| CallError::new(e.to_string()))?;
        if next.compare(&cur) == Ordering::Equal {
            return Err(CallError::new(format!(
                "step {} is too small to advance from {}",
                step.value(),
                cur.value()
            )));
        }
        out.push(Val::num(std::mem::replace(&mut cur, next)));
        if out.len() > 10_000_000 {
            return Err(CallError::new("range too large"));
        }
    }
    Ok(c.make_list(out))
}

/// A comparator `{x: _, y: _, less: bool}` applied to pairs of elements.
struct Sorter {
    cmp: Val,
    err: Option<CallError>,
}

impl Sorter {
    fn new(c: &mut Call<'_>) -> Result<Sorter, CallError> {
        let cmp = c.arg(1);
        let fields = c.as_fields(&cmp)?;
        for f in ["less", "x", "y"] {
            if !fields.iter().any(|(k, _)| k == f) {
                return Err(CallError::new(format!("field not found: {f}")));
            }
        }
        Ok(Sorter { cmp, err: None })
    }

    fn less(&mut self, c: &mut Call<'_>, a: &Val, b: &Val) -> bool {
        if self.err.is_some() {
            return false;
        }
        let xy = c.make_struct(vec![("x".into(), a.clone()), ("y".into(), b.clone())]);
        let u = c.unify(vec![self.cmp.clone(), xy]);
        let r = c.as_fields(&u).and_then(|f| {
            let less = f
                .into_iter()
                .find(|(k, _)| k == "less")
                .map(|(_, v)| v)
                .ok_or_else(|| CallError::new("field not found: less"))?;
            as_less(c, &less)
        });
        match r {
            Ok(b) => b,
            Err(e) => {
                self.err = Some(e);
                true
            }
        }
    }
}

/// The `less` field as a bool, with Go's messages.
fn as_less(c: &mut Call<'_>, v: &Val) -> Result<bool, CallError> {
    let k = c.kind_of(v);
    let concrete = c.is_concrete(v);
    match c.as_bool(v) {
        Ok(b) => Ok(b),
        Err(e) if k.is_bottom() => Err(CallError { raw: false, ..e }),
        Err(_) if !concrete => Err(CallError::incomplete(format!(
            "incomplete bool: {}",
            k.name()
        ))),
        Err(_) => {
            let text = scalar_text(c, v, k).unwrap_or_else(|| k.name());
            Err(CallError::new(format!(
                "cannot use {text} (type {}) as type bool",
                k.name()
            )))
        }
    }
}

fn sort(c: &mut Call<'_>) -> R {
    let mut l = c.list(0)?;
    let mut s = Sorter::new(c)?;
    // A stable sort gives the same result as Go's `sort.Stable` for any consistent comparator.
    // The standard library's stable sort only asks whether `a < b`, so one call suffices.
    l.sort_by(|a, b| {
        if s.less(c, a, b) {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    });
    match s.err {
        Some(e) => Err(e),
        None => Ok(c.make_list(l)),
    }
}

fn is_sorted(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    let mut s = Sorter::new(c)?;
    let sorted = (1..l.len()).all(|i| !s.less(c, &l[i], &l[i - 1]));
    match s.err {
        Some(e) => Err(e),
        None => Ok(Val::bool(sorted)),
    }
}
