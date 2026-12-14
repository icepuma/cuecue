//! Iteration variables and range operands (go/types/range.go).
use super::super::{Mode, Ty, values};
use super::{Actual, Body, Context, Expr, FuncType, Local, Stmt, Token, assign, components};

fn signature<'a>(ty: &Ty<'a>) -> Option<&'a FuncType> {
    ty.signature.or(match ty.x {
        Expr::FuncType(sig) => Some(sig),
        _ => None,
    })
}

fn iterator<'a>(ty: &Ty<'a>, sig: &'a FuncType) -> Result<Vec<Ty<'a>>, String> {
    let bad = |reason: &str| format!("func must be func(yield func(...) bool): {reason}");
    let mut params = ty.params(sig);
    let Some(arg) = params.next().filter(|_| params.next().is_none()) else {
        return Err(bad("wrong argument count"));
    };
    if sig.results.as_ref().is_some_and(|r| r.num_fields() > 0) {
        return Err(bad("unexpected results"));
    }
    let callback = arg
        .common_under(|_| Ok(()))
        .map_err(|why| bad(&format!("in yield type, {why}")))?;
    let Some(yield_sig) = signature(&callback) else {
        return Err(bad("argument is not func"));
    };
    let args: Vec<_> = callback.params(yield_sig).collect();
    if args.len() > 2 {
        return Err(bad("yield func has too many parameters"));
    }
    let mut results = yield_sig.results.iter().flat_map(components);
    let result = results
        .next()
        .filter(|_| results.next().is_none())
        .map(|r| callback.at(r));
    if result.as_ref().is_none_or(|r| r.key() != "bool") {
        return Err(bad(
            if result.is_some_and(|r| r.all_basic(|s| s == "bool")) {
                "yield func returns user-defined boolean, not bool"
            } else {
                "yield func does not return bool"
            },
        ));
    }
    if matches!(args.last().map(|arg| arg.x), Some(Expr::Ellipsis { .. })) {
        return Err(format!(
            "yield func of type {} cannot be variadic",
            callback.text()
        ));
    }
    Ok(args)
}

fn range_types<'a>(ty: &Ty<'a>, minor: Option<u32>) -> Result<Vec<Ty<'a>>, String> {
    let u = ty.common_under(|pair| {
        if let Some((t, u)) = pair
            && matches!(u.x, Expr::ChanType {dir, ..} if *dir == crate::go::ast::SEND)
        {
            return Err(format!("receive from send-only channel {}", t.text()));
        }
        Ok(())
    })?;
    if let Some(sig) = signature(&u) {
        if minor.is_some_and(|v| v < 23) {
            return Err("requires go1.23 or later".into());
        }
        return iterator(&u, sig);
    }
    let int = || u.at(values::basic("int").expect("predeclared int type"));
    match u.x {
        Expr::Ident(id) if id.name == "string" => Ok(vec![
            int(),
            u.at(values::basic("rune").expect("predeclared rune type")),
        ]),
        Expr::ArrayType { elt, .. } | Expr::Ellipsis { elt: Some(elt), .. } => {
            Ok(vec![int(), u.at(elt)])
        }
        Expr::Star { x, .. } => {
            let base = u.at(x).underlying();
            let Expr::ArrayType {
                len: Some(_), elt, ..
            } = base.x
            else {
                return Err(String::new());
            };
            Ok(vec![int(), base.at(elt)])
        }
        Expr::MapType { key, value, .. } => Ok(vec![u.at(key), u.at(value)]),
        Expr::ChanType { value, .. } => Ok(vec![u.at(value)]),
        _ if ty.all_integer() => {
            if minor.is_some_and(|v| v < 22) {
                return Err("requires go1.22 or later".into());
            }
            Ok(vec![ty.clone()])
        }
        _ => Err(String::new()),
    }
}

impl<'a> Body<'a> {
    pub(super) fn range(&mut self, c: &mut Context<'a>, s: &'a Stmt) {
        let Stmt::Range {
            key,
            value,
            tok,
            tok_pos,
            x,
            ..
        } = s
        else {
            unreachable!()
        };
        let source = if self.expr(c, x) {
            c.single_operand_in(x, "value", &mut std::collections::BTreeSet::new())
                .unwrap_or_else(|msg| {
                    c.errors.push(msg);
                    None
                })
        } else {
            None
        };
        let site = c.ty(x);
        let mut types = Vec::new();
        if let Some(arg) = &source {
            match range_types(&arg.ty, c.file.go_minor(c.pkg)) {
                Err(cause) => {
                    let mut msg = format!("cannot range over {}", arg.operand(&site));
                    if !cause.is_empty() {
                        msg.push_str(": ");
                        msg.push_str(&cause);
                    }
                    c.error(x.pos(), msg);
                }
                Ok(vars) => {
                    if let Some(extra) = key.iter().chain(value).nth(vars.len()) {
                        let count = if vars.is_empty() {
                            "no iteration variables"
                        } else {
                            "only one iteration variable"
                        };
                        c.error(
                            extra.pos(),
                            format!("range over {} permits {count}", arg.operand(&site)),
                        );
                    }
                    types = vars;
                }
            }
        }
        let integer = source
            .as_ref()
            .filter(|v| (key.is_none() || !types.is_empty()) && v.ty.all_integer());
        let define = *tok == Token::Define;
        let blank = |lhs: &Expr| matches!(lhs, Expr::Ident(id) if id.name == "_");
        if let Some(v) = integer
            && (define || key.as_deref().is_none_or(blank))
        {
            match assign::check_value(&site, v, &v.ty, || "range clause".into()) {
                Ok(errors) => c.report(errors),
                Err((pos, msg)) => c.error(pos, msg),
            }
        }
        let start = self.locals.len();
        for (i, lhs) in key.iter().chain(value).enumerate() {
            if blank(lhs) {
                continue;
            }
            let ty = types.get(i);
            if define {
                let Expr::Ident(id) = lhs.as_ref() else {
                    c.error(
                        lhs.pos(),
                        format!(
                            "invalid syntax tree: cannot declare {}",
                            c.file.operand_text(lhs)
                        ),
                    );
                    continue;
                };
                if let Some(old) = self.locals[start..].iter().find(|l| l.id.name == id.name) {
                    c.error(id.pos(), format!("{} redeclared in this block", id.name));
                    c.error(old.id.pos(), format!("\tother declaration of {}", id.name));
                    continue;
                }
                self.locals.push(Local {
                    id,
                    typ: ty.map(|t| t.x),
                    init: None,
                    used: ty.is_none(),
                    kind: Token::Var,
                });
            } else if let Some(ty) = ty {
                if self.local(lhs).is_some() {
                    self.bind(c, lhs, false);
                } else if !self.expr(c, lhs) {
                    continue;
                }
                let Some(dest) = Self::value(c, lhs) else {
                    continue;
                };
                if !matches!(dest.mode, Mode::Variable | Mode::MapIndex) {
                    c.error(
                        lhs.pos(),
                        format!(
                            "cannot assign to {} (neither addressable nor a map index expression)",
                            c.file.operand_text(lhs)
                        ),
                    );
                    continue;
                }
                let value = Actual {
                    x: lhs,
                    ty: ty.clone(),
                    untyped: None,
                    mode: Mode::Value,
                };
                let (arg, usage) = integer.map_or((&value, "assignment"), |v| (v, "range clause"));
                match assign::check_value(&site, arg, &dest.ty, || usage.into()) {
                    Err((pos, msg)) => c.error(pos, msg),
                    Ok(errors) => {
                        c.report(errors);
                        if integer.is_some()
                            && arg.untyped.is_some()
                            && !dest.ty.all_integer()
                            && !dest.ty.underlying().interface()
                        {
                            c.error(
                                lhs.pos(),
                                format!("cannot use iteration variable of type {}", dest.ty.text()),
                            );
                        }
                    }
                }
            }
        }
        if define && self.locals.len() == start {
            c.error(*tok_pos, "no new variables on left side of :=");
        }
    }
}
