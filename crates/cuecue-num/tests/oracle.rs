//! Differential test against `cue` v0.18.0: every expression in `data/oracle.tsv` must export to
//! exactly the JSON and CUE text, or fail with exactly the error message, that `cue` gave.
//! Regenerate the data with `tests/oracle/generate.py`.
//!
//! Expressions are parsed with `cuecue-syntax`, and literal tokens are decoded from their spans,
//! as the evaluator will do.

use cuecue_num::{Num, NumError, math, parse_literal};
use cuecue_syntax::{BinaryOp, Decl, ExprId, ExprKind, FileId, UnaryOp, parse_file};
use std::fmt::Write;

enum Val {
    Num(Num),
    Bool(bool),
}

#[allow(clippy::needless_pass_by_value)] // used with `map_err`
fn arith(e: NumError) -> String {
    format!("failed arithmetic: {e}")
}

fn eval(ast: &cuecue_syntax::Ast, src: &str, id: ExprId) -> Result<Val, String> {
    let e = ast[id];
    let num = |id| match eval(ast, src, id)? {
        Val::Num(n) => Ok(n),
        Val::Bool(_) => Err("not a number".to_owned()),
    };
    match e.kind {
        ExprKind::Int | ExprKind::Float => {
            let text = &src[e.span.start as usize..e.span.end as usize];
            parse_literal(text).map(Val::Num).map_err(|e| e.to_string())
        }
        ExprKind::Paren(x) => eval(ast, src, x),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            x,
        } => Ok(Val::Num(num(x)?.neg())),
        ExprKind::Unary {
            op: UnaryOp::Pos,
            x,
        } => Ok(Val::Num(num(x)?)),
        ExprKind::Binary { op, x, y } => {
            let (a, b) = (num(x)?, num(y)?);
            let ord = a.compare(&b);
            Ok(match op {
                BinaryOp::Add => Val::Num(a.add(&b).map_err(arith)?),
                BinaryOp::Sub => Val::Num(a.sub(&b).map_err(arith)?),
                BinaryOp::Mul => Val::Num(a.mul(&b).map_err(arith)?),
                BinaryOp::Quo => Val::Num(a.quo(&b).map_err(arith)?),
                BinaryOp::Eql => Val::Bool(ord.is_eq()),
                BinaryOp::Neq => Val::Bool(ord.is_ne()),
                BinaryOp::Lss => Val::Bool(ord.is_lt()),
                BinaryOp::Leq => Val::Bool(ord.is_le()),
                BinaryOp::Gtr => Val::Bool(ord.is_gt()),
                BinaryOp::Geq => Val::Bool(ord.is_ge()),
                _ => return Err(format!("unsupported operator {op:?}")),
            })
        }
        ExprKind::Call { func, args, .. } => {
            let name = match ast[func].kind {
                ExprKind::Ident(s) => ast.name(s).to_owned(),
                ExprKind::Selector { x, sel, .. } => match ast[x].kind {
                    ExprKind::Ident(p) => format!("{}.{}", ast.name(p), ast.name(sel.name)),
                    _ => return Err("bad call".to_owned()),
                },
                _ => return Err("bad call".to_owned()),
            };
            let args = ast[args]
                .iter()
                .map(|a| num(a.value))
                .collect::<Result<Vec<_>, _>>()?;
            call(&name, &args).map_err(|e| format!("error in call to {name}: {e}"))
        }
        _ => Err(format!("unsupported expression {:?}", e.kind)),
    }
}

fn call(name: &str, a: &[Num]) -> Result<Val, NumError> {
    let int = |r: Result<cuecue_num::Int, NumError>| r.map(|i| Val::Num(Num::from_int(&i)));
    let num = |r: Result<Num, NumError>| r.map(Val::Num);
    match name {
        "div" => num(a[0].int_div(&a[1])),
        "mod" => num(a[0].int_mod(&a[1])),
        "quo" => num(a[0].int_quo(&a[1])),
        "rem" => num(a[0].int_rem(&a[1])),
        "math.Abs" => Ok(Val::Num(math::abs(&a[0]))),
        "math.Floor" => int(math::floor(&a[0])),
        "math.Ceil" => int(math::ceil(&a[0])),
        "math.Trunc" => int(math::trunc(&a[0])),
        "math.Round" => int(math::round(&a[0])),
        "math.RoundToEven" => int(math::round_to_even(&a[0])),
        "math.Sqrt" => Ok(Val::Num(math::sqrt(&a[0]))),
        "math.Exp" => num(math::exp(&a[0])),
        "math.Exp2" => num(math::exp2(&a[0])),
        "math.Log" => num(math::log(&a[0])),
        "math.Log10" => num(math::log10(&a[0])),
        "math.Log2" => num(math::log2(&a[0])),
        "math.Cbrt" => num(math::cbrt(&a[0])),
        "math.Signbit" => Ok(Val::Bool(math::signbit(&a[0]))),
        "math.Pow" => num(math::pow(&a[0], &a[1])),
        "math.Copysign" => Ok(Val::Num(math::copysign(&a[0], &a[1]))),
        "math.Dim" => num(math::dim(&a[0], &a[1])),
        "math.MultipleOf" => math::multiple_of(&a[0], &a[1]).map(Val::Bool),
        "math.Pow10" => {
            let n = a[0]
                .to_int()
                .and_then(|i| i.to_i64())
                .and_then(|i| i32::try_from(i).ok());
            Ok(Val::Num(math::pow10(n.unwrap_or_default())))
        }
        _ => Err(NumError::Message(format!("unknown function {name}").into())),
    }
}

/// What this crate gives for `expr`, in the shape of a line of `oracle.tsv`.
fn actual(expr: &str) -> String {
    let src = format!("x: {expr}\n");
    let res = parse_file(&src, FileId(0));
    if !res.diagnostics.is_empty() {
        return format!("parse error: {:?}", res.diagnostics);
    }
    let ast = &res.ast;
    let Decl::Field(field) = &ast[ast.file.decls][0] else {
        return "no field".to_owned();
    };
    match eval(ast, &src, field.value) {
        Ok(Val::Bool(b)) => format!("{b}\t{b}"),
        Ok(Val::Num(n)) => {
            let json = n.to_json();
            let json = if json.contains("Infinity") || json.contains("NaN") {
                "!json".into()
            } else {
                json
            };
            format!("{json}\t{}", n.to_cue())
        }
        Err(e) => format!("error\t{e}"),
    }
}

#[test]
fn agrees_with_cue() {
    let data = include_str!("data/oracle.tsv");
    let mut total = 0;
    let mut failures = String::new();
    let mut failed = 0;
    for line in data.lines() {
        let (expr, want) = line.split_once('\t').unwrap_or((line, ""));
        total += 1;
        let got = actual(expr);
        if got != want {
            failed += 1;
            if failed <= 40 {
                let _ = writeln!(failures, "{expr}\n    want {want}\n    got  {got}");
            }
        }
    }
    let rate = 100.0 * f64::from(total - failed) / f64::from(total);
    println!(
        "agreement with cue v0.18.0: {}/{total} ({rate:.2}%)",
        total - failed
    );
    assert!(
        failed == 0,
        "{failed} of {total} cases disagree with cue:\n{failures}"
    );
}
