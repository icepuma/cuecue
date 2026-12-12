//! Conversions between builtin arguments/results and the plain Rust types of `cuecue-stdlib`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Val};
use cuecue_num::{Decimal, Int, Num, NumKind, parse_literal};
use cuecue_stdlib::StdError;
use dashu_int::IBig;

/// A stdlib error as a call error (`error in call to pkg.F: msg`).
#[allow(clippy::needless_pass_by_value)] // used as `map_err(std)`
pub(crate) fn std(e: StdError) -> CallError {
    CallError::new(e.message().to_owned())
}

pub(crate) fn int_to_ibig(i: &Int) -> IBig {
    match i.to_i64() {
        Some(v) => IBig::from(v),
        None => i.to_string().parse().unwrap_or_default(),
    }
}

/// Argument `i` as a big integer.
pub(crate) fn big(c: &mut Call<'_>, i: usize) -> Result<IBig, CallError> {
    let v = c.arg(i);
    big_of(c, &v)
}

pub(crate) fn big_of(c: &mut Call<'_>, v: &Val) -> Result<IBig, CallError> {
    let n = c.as_num(v)?;
    match n.to_int() {
        Some(i) => Ok(int_to_ibig(&i)),
        None => Err(CallError::new(format!(
            "cannot use {} (type float) as int",
            n.to_cue()
        ))),
    }
}

/// An integer result.
pub(crate) fn from_big(v: &IBig) -> Val {
    match i64::try_from(v) {
        Ok(i) => Val::int(i),
        Err(_) => parse_literal(&v.to_string()).map_or_else(|_| Val::int(0), Val::num),
    }
}

pub(crate) fn from_int(i: &Int) -> Val {
    Val::num(Num::from_int(i))
}

/// Argument `i` as a `float64`, as Go's `CallCtxt.Float64` converts it.
pub(crate) fn f64_arg(c: &mut Call<'_>, i: usize) -> Result<f64, CallError> {
    let n = c.num(i)?;
    let at = c.arg_pos(i);
    n.value().to_f64().ok_or_else(|| {
        let up = if n.value().is_negative() {
            "down"
        } else {
            "up"
        };
        CallError::new(format!(
            "cannot use {} (type {}) as float64 in argument {i}: value was rounded {up}",
            n.value(),
            if n.is_int() { "int" } else { "float" }
        ))
        .at(at)
    })
}

/// A `float64` result.
pub(crate) fn float(f: f64) -> Val {
    Val::num(Num::new(NumKind::Float, Decimal::from_f64(f)))
}

/// Argument `i` as a list, as Go's `CallCtxt.getList` reads the list of a typed list
/// argument (`NumList`, `StringList`): a value that is not a list yet is incomplete.
fn list_arg(c: &mut Call<'_>, i: usize) -> Result<Vec<Val>, CallError> {
    let v = c.arg(i);
    match c.as_list(&v) {
        Ok(l) => Ok(l),
        Err(e) => {
            let k = c.kind_of(&v);
            if e.incomplete && !k.is_bottom() && k.overlaps(Kind::LIST) {
                Err(CallError::incomplete(format!(
                    "non-concrete list for argument {i}"
                )))
            } else {
                Err(e)
            }
        }
    }
}

/// Checks element `n` of list argument `i` against kind `want` (`what`: `number`,
/// `string`), with Go's `NumList`/`StringList` messages: an element of another kind is an
/// error, reported at the element, a non-concrete one is incomplete.
fn check_elem(
    c: &mut Call<'_>,
    v: &Val,
    n: usize,
    i: usize,
    want: Kind,
    what: &str,
) -> Result<(), CallError> {
    let k = c.kind_of(v);
    if k.is_bottom() || (k.leq(want) && c.is_concrete(v)) {
        return Ok(());
    }
    if !k.overlaps(want) {
        let text = scalar_text(c, v, k).unwrap_or_else(|| c.format(v));
        let mut e = CallError::new(format!(
            "invalid list element {n} in argument {i} to call: cannot use value {text} ({}) as {what}",
            k.name()
        ));
        e.at_all(&c.positions(v));
        return Err(e);
    }
    let text = c.format(v);
    // Go's `NewErrf(..., w, ...)`: also where the element is written.
    let mut e = CallError::incomplete(format!(
        "non-concrete value {text} for element {n} of {what} list argument {i}"
    ));
    e.at_all(&c.positions(v));
    Err(e)
}

/// Argument `i` as a list of numbers (Go's `CallCtxt.NumList`).
pub(crate) fn nums(c: &mut Call<'_>, i: usize) -> Result<Vec<Num>, CallError> {
    let l = list_arg(c, i)?;
    let mut out = Vec::with_capacity(l.len());
    for (n, v) in l.iter().enumerate() {
        check_elem(c, v, n, i, Kind::NUMBER, "number")?;
        out.push(c.as_num(v)?);
    }
    Ok(out)
}

/// A list of strings.
pub(crate) fn string_list<S: AsRef<str>>(c: &mut Call<'_>, items: &[S]) -> Val {
    let v = items.iter().map(|s| Val::string(s.as_ref())).collect();
    c.make_list(v)
}

/// Argument `i` as a list of strings, with Go's `CallCtxt.StringList` error message.
pub(crate) fn string_args(c: &mut Call<'_>, i: usize) -> Result<Vec<String>, CallError> {
    let l = list_arg(c, i)?;
    let mut out = Vec::with_capacity(l.len());
    for (n, v) in l.iter().enumerate() {
        check_elem(c, v, n, i, Kind::STRING, "string")?;
        out.push(c.as_string(v)?);
    }
    Ok(out)
}

/// A concrete scalar in CUE syntax, for messages.
pub(crate) fn scalar_text(c: &mut Call<'_>, v: &Val, k: Kind) -> Option<String> {
    if k == Kind::NULL {
        return Some("null".into());
    }
    if k == Kind::BOOL {
        return c.as_bool(v).ok().map(|b| b.to_string());
    }
    if k.leq(Kind::NUMBER) {
        return c.as_num(v).ok().map(|n| n.to_cue());
    }
    if k == Kind::STRING {
        return c.as_string(v).ok().map(|s| format!("{s:?}"));
    }
    if k == Kind::BYTES {
        return c
            .as_bytes(v)
            .ok()
            .map(|b| format!("'{}'", String::from_utf8_lossy(&b)));
    }
    None
}

/// Argument `i` as an integer within `min..=max`, with Go's messages for arguments declared as
/// sized Go integers (`typ` is `int32`, `uint`, ...).
pub(crate) fn bounded(
    c: &mut Call<'_>,
    i: usize,
    min: i128,
    max: i128,
    typ: &str,
) -> Result<i128, CallError> {
    let b = big(c, i)?;
    if min == 0 && b < IBig::ZERO {
        return Err(CallError::new(format!(
            "cannot use {b} (type int) as {typ} in argument {i}"
        )));
    }
    match i128::try_from(&b) {
        Ok(v) if (min..=max).contains(&v) => Ok(v),
        _ => Err(CallError::new(format!(
            "int {b} overflows {typ} in argument {i}"
        ))),
    }
}

/// A validator's error: as a validator (`"x" & net.IPv4`) Go reports it after `invalid value
/// X (does not satisfy V): ` without the `error in call to` prefix a plain call gets.
pub(crate) fn verr(c: &Call<'_>, e: CallError) -> CallError {
    CallError {
        raw: c.in_validator(),
        ..e
    }
}

/// A concrete value in CUE syntax as Go's `%v` of a `cue.Value` prints it in messages
/// (`[1, 2]`, `{a: 1}`); non-concrete parts print as their kind.
pub(crate) fn cue_text(c: &mut Call<'_>, v: &Val) -> String {
    let k = c.kind_of(v);
    if k == Kind::LIST {
        let l = c.as_list(v).unwrap_or_default();
        let items: Vec<String> = l.iter().map(|e| cue_text(c, e)).collect();
        return format!("[{}]", items.join(", "));
    }
    if k == Kind::STRUCT {
        let f = c.as_fields(v).unwrap_or_default();
        let items: Vec<String> = f
            .iter()
            .map(|(n, e)| format!("{n}: {}", cue_text(c, e)))
            .collect();
        return format!("{{{}}}", items.join(", "));
    }
    if c.is_concrete(v) {
        scalar_text(c, v, k).unwrap_or_else(|| k.name())
    } else {
        k.name()
    }
}

/// An argument Go declares as `int64`.
pub(crate) fn int64(c: &mut Call<'_>, i: usize) -> Result<i64, CallError> {
    let v = bounded(c, i, i64::MIN.into(), i64::MAX.into(), "int64")?;
    Ok(i64::try_from(v).unwrap_or_default())
}

/// A failed validator: as a validator (`[] & list.MinItems(1)`) Go explains the failure
/// after `does not satisfy ...`; called directly it is plain `false`.
pub(crate) fn fail(c: &Call<'_>, why: impl FnOnce() -> String) -> Result<Val, CallError> {
    if c.in_validator() {
        Err(CallError::raw(why()))
    } else {
        Ok(Val::bool(false))
    }
}
