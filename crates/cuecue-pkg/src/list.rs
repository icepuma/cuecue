//! `list`: structural list operations, implemented on [`Val`] directly.

use std::cmp::Ordering;

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_num::Num;

use crate::arg::{fail, nums, scalar_text, string_args, string_list, verr};
use crate::equal::{contains, equal_pairs};

type R = Result<Val, CallError>;

const L: Kind = Kind::LIST;
const I: Kind = Kind::INT;
const N: Kind = Kind::NUMBER;
const T: Kind = Kind::TOP;

/// `adt.MaxRepeatCount`.
const MAX_REPEAT_COUNT: i64 = 1_000_000;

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
        .validator("Contains", &[L, T], |c| Ok(Val::bool(contains(c))))
        .raw_validator("MatchN", &[L, T, T], match_n)
        .func("Avg", &[L], N, avg)
        .func("Max", &[L], N, |c| extreme(c, Ordering::Less))
        .func("Min", &[L], N, |c| extreme(c, Ordering::Greater))
        .func("Product", &[L], N, product)
        .func("Range", &[N, N, N], L, range)
        .func("Sum", &[L], N, |c| sum(c).map(Val::num))
        .func("Sort", &[L, T], L, sort)
        .func("SortStable", &[L, T], L, sort)
        .func("SortStrings", &[L], L, |c| {
            let mut l = string_args(c, 0)?;
            l.sort_unstable();
            Ok(string_list(c, &l))
        })
        .validator("IsSorted", &[L, T], is_sorted)
        .validator("IsSortedStrings", &[L], |c| {
            let l = string_args(c, 0)?;
            Ok(Val::bool(l.is_sorted()))
        })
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
    c.check_list_size(l.len().saturating_mul(n))?;
    let out = (0..n).flat_map(|_| l.iter().cloned()).collect();
    Ok(c.make_list(out))
}

/// The elements of a list, with Go's `cue.Value.List` error message.
fn list_of(c: &mut Call<'_>, v: &Val) -> Result<Vec<Val>, CallError> {
    let pos = c.positions(v);
    c.as_list(v).map_err(|mut e| {
        if let Some(rest) = e.msg.strip_prefix("cannot use ") {
            e.msg = format!("cannot use value {rest}");
            // Go's `cue.Value` error is where the value is written.
            e.pos = pos;
        }
        e
    })
}

fn concat(c: &mut Call<'_>) -> R {
    let mut out = Vec::new();
    for e in c.list(0)? {
        let items = list_of(c, &e)?;
        c.check_list_size(out.len().saturating_add(items.len()))?;
        out.extend(items);
    }
    Ok(c.make_list(out))
}

fn flatten_n(c: &mut Call<'_>) -> R {
    fn go(c: &mut Call<'_>, v: &Val, depth: i64, out: &mut Vec<Val>) -> Result<(), CallError> {
        for e in list_of(c, v)? {
            let e = c.default_value(e);
            if depth != 0 && c.kind_of(&e) == Kind::LIST {
                go(c, &e, depth.saturating_sub(1), out)?;
            } else {
                c.check_list_size(out.len() + 1)?;
                out.push(e);
            }
        }
        Ok(())
    }
    let v = c.arg(0);
    let depth = c.int(1)?;
    let mut out = Vec::new();
    go(c, &v, depth, &mut out).map_err(|e| e.at(c.arg_pos(0)))?;
    Ok(c.make_list(out))
}

/// Go's `MinItems`: too few elements are an error, incomplete if the list is open (more
/// could still be added).
fn min_items(c: &mut Call<'_>) -> R {
    let n = c.list(0)?.len();
    let min = c.int(1)?;
    let n = i64::try_from(n).unwrap_or(i64::MAX);
    if n >= min {
        return Ok(Val::bool(true));
    }
    let open = c.is_open(&c.arg(0));
    fail(c, || format!("len(list) < MinItems({min}) ({n} < {min})")).map_err(|mut e| {
        e.incomplete = open;
        e
    })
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

/// Go's `UniqueItems`: two equal elements are an error, incomplete unless the later one is
/// final (it could still become different); the search stops at the first final pair.
fn unique_items(c: &mut Call<'_>) -> R {
    let l = c.list(0)?;
    let (pairs, defaults) = equal_pairs(c);
    let mut pair = None;
    let mut is_final = false;
    for (i, j) in pairs {
        pair = Some((i, j));
        if c.is_final(&l[j]) {
            is_final = true;
            break;
        }
    }
    let Some((i, j)) = pair else {
        return Ok(Val::bool(true));
    };
    if !c.in_validator() {
        return Ok(Val::bool(false));
    }
    let k = c.kind_of(&l[i]);
    let msg = if k == Kind::LIST || k == Kind::STRUCT || defaults[i] || !c.is_concrete(&l[i]) {
        format!("equal values at position {i} and {j}")
    } else {
        format!("equal value ({}) at position {i} and {j}", c.format(&l[i]))
    };
    let mut e = CallError::raw(msg);
    e.incomplete = !is_final;
    Err(e)
}

fn match_n(c: &mut Call<'_>) -> R {
    // Go reads both schemas before checking whether the list is available.
    let items = c.list(0);
    let n = c.schema(1);
    let m = c.schema(2);
    let mut count = 0i64;
    for e in items? {
        let u = c.unify(vec![m.clone(), e]);
        if c.check_final(&u).is_ok() {
            count += 1;
        }
    }
    let u = c.unify(vec![n.clone(), Val::int(count)]);
    if !c.kind_of(&u).is_bottom() {
        return Ok(Val::bool(true));
    }
    let n = c.format(&n);
    Ok(c.validation_failure(&m, format!("matches {count} list items, want {n}")))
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
        // Decimal addition can round. Check each element as it is generated.
        c.check_list_size(out.len() + 1)?;
        let next = cur.add(&step).map_err(|e| CallError::new(e.to_string()))?;
        if next.compare(&cur) == Ordering::Equal {
            return Err(CallError::new(format!(
                "step {} is too small to advance from {}",
                step.value(),
                cur.value()
            )));
        }
        out.push(Val::num(std::mem::replace(&mut cur, next)));
    }
    // Range returns the original start followed by the results of
    // adt.NumAdd, which have no source of their own.
    let mut pos = c.arg_pos(0);
    Ok(c.make_list_with_positions(
        out.into_iter()
            .map(|value| (value, std::mem::replace(&mut pos, cuecue_eval::Pos::NONE))),
    ))
}

/// A comparator `{x: _, y: _, less: bool}` applied to pairs of elements.
struct Sorter {
    cmp: Val,
    err: Option<CallError>,
}

impl Sorter {
    fn new(c: &mut Call<'_>) -> Result<Sorter, CallError> {
        let cmp = c.arg(1);
        for f in ["less", "x", "y"] {
            c.member(&cmp, f)?;
        }
        Ok(Sorter { cmp, err: None })
    }

    fn less(&mut self, c: &mut Call<'_>, a: &Val, b: &Val) -> bool {
        if self.err.is_some() {
            return false;
        }
        let u = c.bind_fields(&self.cmp, &[("x", a), ("y", b)]);
        let r = c.member(&u, "less").and_then(|less| as_less(c, &less));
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
/// Go reads it as a `cue.Value`, so an error about it is at the value too.
fn as_less(c: &mut Call<'_>, v: &Val) -> Result<bool, CallError> {
    let k = c.kind_of(v);
    let concrete = c.is_concrete(v);
    let mut e = match c.as_bool(v) {
        Ok(b) => return Ok(b),
        Err(e) if k.is_bottom() => return Err(CallError { raw: false, ..e }),
        Err(_) if !concrete => CallError::incomplete(format!("incomplete bool: {}", k.name())),
        Err(_) => {
            let text = scalar_text(c, v, k).unwrap_or_else(|| k.name());
            CallError::new(format!(
                "cannot use {text} (type {}) as type bool",
                k.name()
            ))
        }
    };
    e.at_all(&c.positions(v));
    Err(e)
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
        Some(e) => Err(verr(c, e)),
        None => Ok(Val::bool(sorted)),
    }
}
