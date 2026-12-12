//! Predeclared builtins: `len`, `close`, `and`, `or`, `div`, `mod`, `quo`, `rem`, `error`.

use super::{Call, CallError, Imp, Mode, Package, Val};
use crate::engine::Closing;
use crate::ir::Ir;
use crate::kind::Kind;
use crate::num::Num;
use crate::value::Value;

pub(super) fn package() -> Package {
    let int2 = [Kind::INT, Kind::INT];
    Package::new("")
        .func_with(
            "len",
            &[Kind::STRUCT | Kind::LIST | Kind::BYTES | Kind::STRING],
            Kind::INT,
            super::Mode::Value,
            super::Imp::Static(len),
        )
        .raw_func("close", &[Kind::TOP], Kind::TOP, close)
        .raw_func("__closeAll", &[Kind::TOP], Kind::TOP, close_all)
        .raw_func("__reclose", &[Kind::TOP], Kind::TOP, reclose)
        .raw_func("testExperiment", &[Kind::TOP], Kind::TOP, test_experiment)
        .func_with(
            "and",
            &[Kind::LIST],
            Kind::TOP,
            Mode::Value,
            Imp::Static(and),
        )
        .raw_func("or", &[Kind::LIST], Kind::TOP, or)
        .func("div", &int2, Kind::INT, div)
        .func("mod", &int2, Kind::INT, modulo)
        .func("quo", &int2, Kind::INT, quo)
        .func("rem", &int2, Kind::INT, rem)
        .raw_func("error", &[Kind::STRING], Kind::BOTTOM, error)
        .added("v0.14.0")
        .raw_validator("matchN", &[Kind::TOP, Kind::TOP, Kind::LIST], match_n)
        .raw_validator(
            "matchIf",
            &[Kind::TOP, Kind::TOP, Kind::TOP, Kind::TOP],
            match_if,
        )
}

/// Go's `finalizeSelf` and `bottom`: the validated value as data (`ToDataAll`, which drops
/// all but the regular fields present, without checking them), or `None` if the value is
/// an error itself. A value that is not a struct or list is checked as is.
fn data_or_self(c: &mut Call<'_>) -> Result<Option<Val>, CallError> {
    if !c.in_validator() {
        return Err(CallError::new(format!(
            "{} is a validator and should not be used as a function",
            c.name()
        )));
    }
    let v = c.arg(0);
    let k = c.kind_of(&v);
    match &v.0 {
        crate::value::Value::Bottom(_) => return Ok(None),
        crate::value::Value::Vertex(w) => {
            let w = c.eng.store.deref(*w);
            if c.eng.store.v(w).err.is_some() {
                return Ok(None);
            }
        }
        _ => {}
    }
    if !k.overlaps(Kind::STRUCT | Kind::LIST) {
        return Ok(Some(v));
    }
    Ok(Some(c.data_all(&v)))
}

/// `matchN(n, [schemas])`: the value satisfies `n` of the schemas.
fn match_n(c: &mut Call<'_>) -> Result<Val, CallError> {
    let Some(v) = data_or_self(c)? else {
        return Ok(Val::bool(false));
    };
    let n = c.arg(1);
    let schemas = c.list(2)?;
    let (mut count, mut possible) = (0i64, 0i64);
    let mut errs = Vec::new();
    for s in schemas {
        let u = c.unify(vec![v.clone(), s]);
        let es = c.validate_final(&u);
        if es.is_empty() {
            count += 1;
        } else if es.iter().all(|e| e.incomplete) {
            possible += 1;
        }
        errs.extend(es);
    }
    let u = c.unify(vec![n.clone(), Val::int(count)]);
    if !c.kind_of(&u).is_bottom() {
        return Ok(Val::bool(true));
    }
    let msg = format!("{count} matched, expected {}", c.format(&n));
    // More schemas may match once the value is complete.
    let lo = Val::int(count);
    let hi = Val::int(count + possible);
    let could = possible > 0 && {
        let ge = c.bound(">=", &lo);
        let le = c.bound("<=", &hi);
        let u = c.unify(vec![n, ge, le]);
        !c.kind_of(&u).is_bottom()
    };
    let mut e = if could {
        CallError::incomplete(msg)
    } else {
        CallError::raw(msg)
    };
    // Go adds the errors of the schemas that failed, only those that may still resolve if
    // the count may.
    // AddBottom records schema errors on the current OpContext. Only
    // the count error belongs to the vertex returned by Value.Validate.
    if !c.eng.value_validation {
        e.children = errs
            .into_iter()
            .filter(|x| !could || x.incomplete)
            .collect();
    }
    Err(e)
}

/// `matchIf(if, then, else)`: the value satisfies `then` if it satisfies `if`, else `else`.
fn match_if(c: &mut Call<'_>) -> Result<Val, CallError> {
    let Some(v) = data_or_self(c)? else {
        return Ok(Val::bool(false));
    };
    let cond = c.unify(vec![v.clone(), c.arg(1)]);
    // Go validates with `finalCfg`: errors, incomplete ones too, but not concreteness.
    let branch = if c.validate_final(&cond).is_empty() {
        c.arg(2)
    } else {
        c.arg(3)
    };
    let u = c.unify(vec![v, branch]);
    let mut errs = c.validate_final(&u).into_iter();
    match errs.next() {
        None => Ok(Val::bool(true)),
        Some(mut first) => {
            // Go's `Validate` returns its errors combined: incomplete only if all are.
            let rest: Vec<_> = errs.collect();
            first.incomplete &= rest.iter().all(|e| e.incomplete);
            first.path = None;
            first.children.extend(rest);
            Err(CallError { raw: true, ..first })
        }
    }
}

fn len(c: &mut Call<'_>) -> Result<Val, CallError> {
    let v = c.arg(0);
    if matches!(v.0, crate::value::Value::Bottom(_)) {
        return Ok(v);
    }
    let k = c.kind_of(&v);
    // Go's lenBuiltin: a list or struct counts its elements or fields, a string or bytes
    // value its bytes; anything else, such as `string`, is incomplete.
    let n = if k == Kind::LIST {
        c.as_list(&v)?.len()
    } else if k == Kind::STRUCT {
        c.as_fields(&v)?.len()
    } else if let crate::value::Value::Str(s) = &v.0 {
        s.len()
    } else if let crate::value::Value::Bytes(b) = &v.0 {
        b.len()
    } else if k.overlaps(Kind::STRUCT | Kind::LIST | Kind::BYTES | Kind::STRING) {
        let s = c.eng.fmt_value(&v.0);
        // Go's `NewErrf(.., v, ..)`: also where the argument's value is written.
        let mut pos = c.positions(&v);
        if pos.is_empty() && !c.arg_pos(0).is_none() {
            pos = vec![c.arg_pos(0)];
        }
        return Err(CallError {
            pos,
            ..CallError::incomplete(format!("incomplete argument {s} (type {})", k.name()))
        });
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

/// What the argument of `__closeAll` or `__reclose` is, as Go checks it.
enum ArgForm {
    Literal,
    /// A `close(...)` call (allowed for `__reclose`).
    CloseCall,
    OtherCall,
    Other,
}

fn arg_form(c: &Call<'_>, name: &str) -> Result<ArgForm, CallError> {
    let Some(&e) = c.exprs.first() else {
        return Ok(ArgForm::Other);
    };
    let prog = &c.eng.prog;
    let form = match prog.ir(e) {
        Ir::Struct(_) | Ir::List { .. } => ArgForm::Literal,
        Ir::Call { func, .. } => match prog.ir(*func) {
            Ir::Builtin(f) if c.eng.registry.func(*f).is_some_and(|f| f.name == "close") => {
                ArgForm::CloseCall
            }
            _ => ArgForm::OtherCall,
        },
        _ => ArgForm::Other,
    };
    if matches!(form, ArgForm::Literal | ArgForm::CloseCall)
        && !prog.explicit_open.contains(&prog.pos(e).file)
    {
        return Err(CallError::new(format!(
            "{name} may only be used when explicitopen is enabled"
        )));
    }
    Ok(form)
}

/// `__closeAll(x)`: the struct or list literal `x`, closed recursively.
fn close_all(c: &mut Call<'_>) -> Result<Val, CallError> {
    if !matches!(arg_form(c, "__closeAll")?, ArgForm::Literal) {
        return Err(CallError::new("argument must be a struct or list literal"));
    }
    match (c.literal_arg(0), c.arg(0).0) {
        (Some(e), _) => {
            let env = c.env;
            Ok(Val(c.eng.close_expr(e, env, true)))
        }
        (None, v @ Value::Vertex(_)) => Ok(Val(c.eng.close_value(&v, true))),
        _ => Err(CallError::new("struct argument must be concrete")),
    }
}

/// `__test_experiment(x)` (Go's `testExperiment`): `x` in a file with
/// `@experiment(testing)`, an error elsewhere.
fn test_experiment(c: &mut Call<'_>) -> Result<Val, CallError> {
    let testing = (c.exprs.first()).is_some_and(|&e| {
        let file = c.eng.prog.pos(e).file;
        c.eng.prog.testing.contains(&file)
    });
    if testing {
        Ok(c.arg(0))
    } else {
        Err(CallError::new("testing experiment disabled"))
    }
}

/// `__reclose(x)`: `x` closed as strongly as the values spread into it (Go's
/// `ApplyEmbedClosedness`).
fn reclose(c: &mut Call<'_>) -> Result<Val, CallError> {
    match arg_form(c, "__reclose")? {
        ArgForm::Literal | ArgForm::CloseCall => {}
        ArgForm::OtherCall => {
            return Err(CallError::new(
                "argument must be a struct or list literal, or a close() call",
            ));
        }
        ArgForm::Other => {
            return Err(CallError::new("argument must be a struct or list literal"));
        }
    }
    let v = c.arg(0);
    let Value::Vertex(w) = v.0 else {
        return Ok(v);
    };
    c.eng.expand(w);
    let w = c.eng.store.deref(w);
    Ok(Val(match c.eng.embed_closing(w) {
        Closing::No => Value::Vertex(w),
        Closing::Once => c.eng.close_value(&Value::Vertex(w), false),
        Closing::Recursively => c.eng.close_value(&Value::Vertex(w), true),
    }))
}

fn and(c: &mut Call<'_>) -> Result<Val, CallError> {
    let l = c.list(0)?;
    Ok(c.unify(l))
}

fn or(c: &mut Call<'_>) -> Result<Val, CallError> {
    let l = c.list(0)?;
    if l.is_empty() {
        // Incomplete: the list may still grow (`or([for k, _ in jobs {k}])`).
        return Err(CallError::incomplete("empty list in call to or"));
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
        // Go's intDivOp returns a Bottom, which finishCall wraps as "error in call to".
        .map_err(|e| CallError::new(e.to_string()))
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
