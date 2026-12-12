//! `strconv`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Const, Package, Val};
use cuecue_num::parse_literal;
use cuecue_stdlib::text::strconv as sc;

use crate::arg::{big, bounded, f64_arg, float, from_big, std};

const S: Kind = Kind::STRING;
const I: Kind = Kind::INT;

/// A `rune` argument.
fn rune(c: &mut Call<'_>, i: usize) -> Result<i64, CallError> {
    let r = bounded(c, i, i32::MIN.into(), i32::MAX.into(), "rune")?;
    Ok(i64::try_from(r).unwrap_or_default())
}

fn rune_fn(c: &mut Call<'_>, f: fn(i64) -> String) -> Result<Val, CallError> {
    Ok(Val::string(f(rune(c, 0)?)))
}

pub fn package() -> Package {
    Package::new("strconv")
        .func("Unquote", &[S], S, |c| {
            Ok(Val::string(sc::unquote(&c.string(0)?).map_err(std)?))
        })
        .func("ParseBool", &[S], Kind::BOOL, |c| {
            Ok(Val::bool(sc::parse_bool(&c.string(0)?).map_err(std)?))
        })
        .func("FormatBool", &[Kind::BOOL], S, |c| {
            Ok(Val::string(sc::format_bool(c.bool(0)?)))
        })
        .func("ParseFloat", &[S, I], Kind::NUMBER, |c| {
            let s = c.string(0)?;
            Ok(float(sc::parse_float(&s, c.int(1)?).map_err(std)?))
        })
        .func("ParseNumber", &[S], Kind::NUMBER, |c| {
            let t = sc::parse_number(&c.string(0)?).map_err(std)?;
            parse_literal(&t)
                .map(Val::num)
                .map_err(|e| CallError::new(e.to_string()))
        })
        .constant("IntSize", Const::Int(64))
        .func("ParseUint", &[S, I, I], I, |c| {
            let s = c.string(0)?;
            let (base, bits) = (c.int(1)?, c.int(2)?);
            Ok(from_big(&sc::parse_uint(&s, base, bits).map_err(std)?))
        })
        .func("ParseInt", &[S, I, I], I, |c| {
            let s = c.string(0)?;
            let (base, bits) = (c.int(1)?, c.int(2)?);
            Ok(from_big(&sc::parse_int(&s, base, bits).map_err(std)?))
        })
        .func("Atoi", &[S], I, |c| {
            Ok(from_big(&sc::atoi(&c.string(0)?).map_err(std)?))
        })
        .func("FormatFloat", &[Kind::NUMBER, Kind::TOP, I, I], S, |c| {
            let f = f64_arg(c, 0)?;
            let v = c.arg(1);
            let k = c.kind_of(&v);
            let fmt = if k == Kind::STRING {
                sc::float_format_from_str(&c.as_string(&v)?).map_err(std)?
            } else if k == Kind::INT {
                sc::float_format_from_int(c.as_int(&v)?).map_err(std)?
            } else {
                return Err(CallError::new(format!("unexpected kind {}", k.name())));
            };
            let (prec, bits) = (c.int(2)?, c.int(3)?);
            Ok(Val::string(
                sc::format_float(f, fmt, prec, bits).map_err(std)?,
            ))
        })
        .func("FormatUint", &[I, I], S, |c| {
            let i = big(c, 0)?;
            Ok(Val::string(sc::format_uint(&i, c.int(1)?).map_err(std)?))
        })
        .func("FormatInt", &[I, I], S, |c| {
            let i = big(c, 0)?;
            Ok(Val::string(sc::format_int(&i, c.int(1)?).map_err(std)?))
        })
        .func("Quote", &[S], S, |c| {
            Ok(Val::string(sc::quote(&c.string(0)?)))
        })
        .func("QuoteToASCII", &[S], S, |c| {
            Ok(Val::string(sc::quote_to_ascii(&c.string(0)?)))
        })
        .func("QuoteToGraphic", &[S], S, |c| {
            Ok(Val::string(sc::quote_to_graphic(&c.string(0)?)))
        })
        .func("QuoteRune", &[I], S, |c| rune_fn(c, sc::quote_rune))
        .func("QuoteRuneToASCII", &[I], S, |c| {
            rune_fn(c, sc::quote_rune_to_ascii)
        })
        .func("QuoteRuneToGraphic", &[I], S, |c| {
            rune_fn(c, sc::quote_rune_to_graphic)
        })
        .validator("IsPrint", &[I], |c| {
            Ok(Val::bool(sc::is_print(rune(c, 0)?)))
        })
        .validator("IsGraphic", &[I], |c| {
            Ok(Val::bool(sc::is_graphic(rune(c, 0)?)))
        })
}
