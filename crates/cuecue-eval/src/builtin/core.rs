//! Predeclared builtins: `len`, `close`, `and`, `or`, `div`, `mod`, `quo`, `rem`, `error`.

use super::{Call, CallError, Package, Val};
use crate::kind::Kind;
use crate::num::Num;

pub(super) fn package() -> Package {
    let int2 = [Kind::INT, Kind::INT];
    Package::new("")
        .raw_func(
            "len",
            &[Kind::STRUCT | Kind::LIST | Kind::BYTES | Kind::STRING],
            Kind::INT,
            len,
        )
        .raw_func("close", &[Kind::TOP], Kind::TOP, close)
        .raw_func("and", &[Kind::LIST], Kind::TOP, and)
        .raw_func("or", &[Kind::LIST], Kind::TOP, or)
        .func("div", &int2, Kind::INT, div)
        .func("mod", &int2, Kind::INT, modulo)
        .func("quo", &int2, Kind::INT, quo)
        .func("rem", &int2, Kind::INT, rem)
        .raw_func("error", &[Kind::STRING], Kind::BOTTOM, error)
}

fn len(c: &mut Call<'_>) -> Result<Val, CallError> {
    let v = c.arg(0);
    if matches!(v.0, crate::value::Value::Bottom(_)) {
        return Ok(v);
    }
    let k = c.kind_of(&v);
    let n = if k == Kind::LIST {
        c.as_list(&v)?.len()
    } else if k == Kind::STRUCT {
        c.as_fields(&v)?.len()
    } else if k == Kind::STRING {
        c.as_string(&v)?.len()
    } else if k == Kind::BYTES {
        c.as_bytes(&v)?.len()
    } else if k.overlaps(Kind::STRUCT | Kind::LIST | Kind::BYTES | Kind::STRING) {
        let s = c.eng.fmt_value(&v.0);
        return Err(CallError::incomplete(format!(
            "incomplete argument {s} (type {})",
            k.name()
        )));
    } else {
        return Err(CallError::new(format!(
            "invalid argument type {}",
            k.name()
        )));
    };
    Ok(Val::int(i64::try_from(n).unwrap_or(i64::MAX)))
}

#[allow(clippy::unnecessary_wraps)] // must match `BuiltinFn`
fn close(c: &mut Call<'_>) -> Result<Val, CallError> {
    let v = c.arg(0);
    Ok(c.close(&v))
}

fn and(c: &mut Call<'_>) -> Result<Val, CallError> {
    let l = c.list(0)?;
    Ok(c.unify(l))
}

fn or(c: &mut Call<'_>) -> Result<Val, CallError> {
    let l = c.list(0)?;
    if l.is_empty() {
        return Err(CallError::raw("empty list in call to or"));
    }
    Ok(c.disjunction(l))
}

fn int_op(
    c: &mut Call<'_>,
    f: fn(&Num, &Num) -> Result<Num, crate::num::NumError>,
) -> Result<Val, CallError> {
    let a = c.num(0)?;
    let b = c.num(1)?;
    f(&a, &b)
        .map(Val::num)
        .map_err(|e| CallError::raw(e.to_string()))
}

fn div(c: &mut Call<'_>) -> Result<Val, CallError> {
    int_op(c, Num::int_div)
}

fn modulo(c: &mut Call<'_>) -> Result<Val, CallError> {
    int_op(c, Num::int_mod)
}

fn quo(c: &mut Call<'_>) -> Result<Val, CallError> {
    int_op(c, Num::int_quo)
}

fn rem(c: &mut Call<'_>) -> Result<Val, CallError> {
    int_op(c, Num::int_rem)
}

fn error(c: &mut Call<'_>) -> Result<Val, CallError> {
    let v = c.arg(0);
    let msg = match c.as_string(&v) {
        Ok(s) => s,
        Err(_) => c.eng.fmt_value(&v.0),
    };
    Err(CallError::raw(msg))
}
