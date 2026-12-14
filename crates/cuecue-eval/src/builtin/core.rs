//! Predeclared builtins: `len`, `close`, `and`, `or`, `div`, `mod`, `quo`, `rem`, `error`.

use super::{ArgumentForm, Call, CallError, Imp, Mode, Package, Val};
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
        .func_with("div", &int2, Kind::INT, Mode::Value, Imp::Static(div))
        .func_with("mod", &int2, Kind::INT, Mode::Value, Imp::Static(modulo))
        .func_with("quo", &int2, Kind::INT, Mode::Value, Imp::Static(quo))
        .func_with("rem", &int2, Kind::INT, Mode::Value, Imp::Static(rem))
        .raw_func("error", &[Kind::STRING], Kind::BOTTOM, |c| {
            Ok(Val(c.eng.error_value(
                &c.arg(0).0,
                c.pos,
                c.arg_pos(0),
                c.arg_form(0),
            )))
        })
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
/// an error itself. Scalar data retains the source of its value.
fn data_or_self(c: &mut Call<'_>) -> Result<Option<Val>, CallError> {
    if !c.in_validator() {
        return Err(CallError::new(format!(
            "{} is a validator and should not be used as a function",
            c.name()
        )));
    }
    let v = c.arg(0);
    match &v.0 {
        crate::value::Value::Bottom(_) => return Ok(None),
        crate::value::Value::Vertex(w) => {
            let w = c.eng.store.deref(*w);
            // Go's ToDataAll finalizes the input before copying its fields.
            c.eng.finish_closedness(w);
            // All children are complete when checks run. A schema may now
            // share the input without descending through its own parent.
            if c.eng.store.v(w).status == crate::store::Status::Finalizing {
                c.eng.store.vm(w).status = crate::store::Status::Final;
            }
            if c.eng.fault(w).is_some() {
                return Ok(None);
            }
        }
        _ => {}
    }
    if c.validation
        .as_ref()
        .is_some_and(|(ctx, _)| ctx.is_cyclic())
    {
        return Err(CallError {
            code: crate::error::ErrCode::StructuralCycle,
            ..CallError::raw("structural cycle")
        });
    }
    Ok(Some(c.data_all(&v)))
}

/// `matchN(n, [schemas])`: the value satisfies `n` of the schemas.
fn match_n(c: &mut Call<'_>) -> Result<Val, CallError> {
    let Some(v) = data_or_self(c)? else {
        return Ok(Val::bool(false));
    };
    let n = c.arg(1);
    let list = c.finalized_list(&c.arg(2));
    let schemas = c.list_values(&list)?;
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
    let cnt = c.new_int(count);
    let u = c.unify(vec![n.clone(), cnt]);
    if !c.kind_of(&u).is_bottom() {
        return Ok(Val::bool(true));
    }
    let msg = format!("{count} matched, expected {}", c.format(&n));
    let pos = c.positions(&n);
    // More schemas may match once the value is complete.
    let lo = Val::int(count);
    let hi = Val::int(count + possible);
    let could = possible > 0 && {
        let ge = c.bound(">=", &lo);
        let le = c.bound("<=", &hi);
        let u = c.unify(vec![n, ge, le]);
        !c.kind_of(&u).is_bottom()
    };
    let e = if could {
        CallError::incomplete(msg)
    } else {
        CallError::raw(msg)
    };
    for err in errs.into_iter().filter(|x| !could || x.incomplete) {
        c.add_bottom(err);
    }
    Err(CallError { pos, ..e })
}

/// `matchIf(if, then, else)`: the value satisfies `then` if it satisfies `if`, else `else`.
fn match_if(c: &mut Call<'_>) -> Result<Val, CallError> {
    let Some(v) = data_or_self(c)? else {
        return Ok(Val::bool(false));
    };
    // Go's schemaArg replays the original reference in the current cycle chain.
    let [cond, yes, no] = [1, 2, 3].map(|i| {
        if let Some(&e) = c.exprs.get(i - 1) {
            Val::vertex(c.eng.temp_vertex(crate::store::ConjExpr::Expr(e), c.env))
        } else {
            c.arg(i)
        }
    });
    let cond = c.unify(vec![v.clone(), cond]);
    // Go validates with `finalCfg`: errors, incomplete ones too, but not concreteness.
    let branch = if c.validate_final(&cond).is_empty() {
        yes
    } else {
        no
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
    let form = c.arg_form(0);
    let k = c.eng.argument_kind(&v.0, form);
    // Go's lenBuiltin: a list or struct counts its elements or fields, a string or bytes
    // value its bytes; anything else, such as `string`, is incomplete.
    let n = if form == ArgumentForm::Value && k == Kind::LIST && matches!(v.0, Value::Vertex(_)) {
        c.list_shape(0)?.len()
    } else if form == ArgumentForm::Value && k == Kind::STRUCT {
        if let Value::Vertex(w) = v.0
            && let Some(&arg) = c.exprs.first()
        {
            c.eng.check_length_fields(w, arg);
        }
        c.struct_len(0)?
    } else if let crate::value::Value::Str(s) = &v.0 {
        s.len()
    } else if let crate::value::Value::Bytes(b) = &v.0 {
        b.len()
    } else if k.overlaps(Kind::STRUCT | Kind::LIST | Kind::BYTES | Kind::STRING) {
        let s = c.eng.fmt_argument(&v.0, form);
        // Go's `NewErrf(.., v, ..)`: also where the argument's value is written.
        let mut pos = if form == ArgumentForm::Value {
            c.positions(&v)
        } else {
            Vec::new()
        };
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

/// Go's getList reads the shape without evaluating the elements. A
/// non-list vertex is a type error. An incomplete expression yields an
/// empty list as well as an error, so or also reports its empty input.
fn read_list(c: &mut Call<'_>) -> Result<Vec<Val>, CallError> {
    let v = c.arg(0).0;
    let form = c.arg_form(0);
    if form == ArgumentForm::Value {
        let value = c.eng.concrete(&v);
        if matches!(value, Value::Vertex(w) if c.eng.store.v(w).is_list) {
            return c.list_values(&value);
        }
        if let Value::Bottom(b) = value {
            return Err(CallError::from_bottom(&b));
        }
    }
    let text = c.eng.fmt_argument(&v, form);
    if let Value::Vertex(w) = v
        && form == ArgumentForm::Element
    {
        let k = c.eng.argument_kind(&v, form);
        let mut err = CallError::raw(format!(
            "cannot use {text} (type {}) as type list",
            k.name()
        ))
        .at(c.pos);
        err.at_all(&c.eng.node_positions(w));
        err.primary = true;
        return Err(err);
    }
    let mut err = CallError::incomplete(format!("incomplete list: {text}")).at(c.arg_pos(0));
    err.raw = true;
    err.primary = true;
    if form == ArgumentForm::Value
        && let Value::Vertex(w) = v
    {
        // Top and disjunctions have no scalar position. Their conjuncts
        // supply the input positions for a raw list argument.
        err.primary = false;
        err.at_all(&c.eng.node_positions(c.eng.store.deref(w)));
    }
    if let Value::Vertex(w) = v
        && c.eng.store.v(w).is_disjunction
    {
        let k = c.eng.argument_kind(&v, form);
        err.children.push(CallError {
            primary: true,
            ..CallError::incomplete(format!("unresolved disjunction {text} (type {})", k.name()))
                .at(c.pos)
        });
    }
    Err(err)
}

fn and(c: &mut Call<'_>) -> Result<Val, CallError> {
    let l = read_list(c)?;
    Ok(c.conjunction(l, false))
}

fn or(c: &mut Call<'_>) -> Result<Val, CallError> {
    let (l, children) = match read_list(c) {
        Ok(l) => (l, Vec::new()),
        Err(err) if err.raw && err.incomplete => (Vec::new(), vec![err]),
        Err(err) => return Err(err),
    };
    if l.is_empty() {
        // Incomplete: the list may still grow (`or([for k, _ in jobs {k}])`).
        return Err(CallError {
            children,
            ..CallError::incomplete("empty list in call to or")
        });
    }
    // Go returns the element itself for a singleton. Wrapping it in a
    // disjunction would start a new alternative and lose its scope.
    if let [value] = l.as_slice() {
        return Ok(value.clone());
    }
    Ok(c.disjunction(l))
}

fn int_op(
    c: &mut Call<'_>,
    f: fn(&Num, &Num) -> Result<Num, crate::num::NumError>,
) -> Result<Val, CallError> {
    // Go's intDivOp reads both numbers before checking for errors.
    // Pos(v) may be absent, for example when v is a reference to top.
    let [a, b] = [0, 1].map(|i| {
        let v = c.arg(i).0;
        if let Value::Num(n) = v {
            return Ok(n);
        }
        let value = c.eng.fmt_argument(&v, c.arg_form(i));
        let mut err = CallError::incomplete(format!(
            "incomplete number in argument to {} builtin: {value}",
            c.name
        ))
        .at(c.arg_pos(i));
        err.raw = true;
        err.primary = true;
        Err(err)
    });
    let (a, b) = match (a, b) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(mut a), Err(b)) => {
            a.children.push(b);
            return Err(a);
        }
        (Err(e), _) | (_, Err(e)) => return Err(e),
    };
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
