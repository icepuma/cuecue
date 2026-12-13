//! Constant min and max follow go/types' ordered argument matching. The
//! chosen operand supplies the value, but all operands determine its type.
use super::{
    BTreeSet, Constant, ConstantType, Expr, IBig, Number, Scope, Token, Writer, basic,
    constant_description, go_expression,
};
use std::cmp::Ordering;

struct Operand<'a> {
    expr: &'a Expr,
    typ: Option<ConstantType<'a>>,
    value: Option<Constant>,
    kind: &'static str,
}

fn identity(n: &str) -> &str {
    match n {
        "byte" => "uint8",
        "rune" => "int32",
        _ => n,
    }
}

impl Operand<'_> {
    fn type_name(&self) -> String {
        self.typ
            .map_or_else(|| format!("untyped {}", self.kind), |t| t.name().to_owned())
    }

    fn compare(&self, other: &Self) -> Option<Ordering> {
        match (self.value.as_ref()?, other.value.as_ref()?) {
            (Constant::Num(a), Constant::Num(b)) => Some(a.compare(b)),
            (Constant::Str(a), Constant::Str(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

impl Number {
    pub(super) fn compare(&self, other: &Self) -> Ordering {
        let order = (&self.n * &other.d).cmp(&(&other.n * &self.d));
        if (self.d < IBig::ZERO) == (other.d < IBig::ZERO) {
            order
        } else {
            order.reverse()
        }
    }
}

impl<'a> Writer<'a> {
    fn ordered_argument(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<Operand<'a>> {
        let (value, typ) = if let Some((value, t)) = self.evaluate(s, x, i, seen) {
            (Some(value), t)
        } else {
            let typ = match x.unparen() {
                Expr::Ident(n) => {
                    let v = s.pkg.value_decl(&n.name)?;
                    Some(ConstantType::Declared(
                        Scope {
                            pkg: s.pkg,
                            file: v.file,
                        },
                        v.typ?,
                    ))
                }
                Expr::CompositeLit { typ: Some(t), .. } => Some(ConstantType::Declared(s, t)),
                Expr::BasicLit(l) if l.kind == Token::Imag => None,
                _ => return None,
            };
            (None, typ)
        };
        let kind = match &value {
            Some(Constant::Bool(_)) => "bool",
            Some(Constant::Str(_)) => "string",
            Some(Constant::Num(n)) if n.float => "float",
            Some(Constant::Num(_)) if matches!(x.unparen(),Expr::BasicLit(l) if l.kind==Token::Char) => {
                "rune"
            }
            Some(Constant::Num(_)) => "int",
            None if typ.is_none() => "complex",
            None => match typ?.basic(self.e) {
                Some("string") => "string",
                Some("float32" | "float64") => "float",
                Some(n) if super::super::numeric(n) => "int",
                _ => "other",
            },
        };
        if !matches!(kind, "string" | "int" | "rune" | "float") {
            let source = go_expression(s, x);
            let desc = match (&value, typ) {
                (Some(Constant::Bool(b)), _) => {
                    constant_description(typ, kind, &b.to_string(), &source)
                }
                (_, Some(t)) => format!("value of type {}", t.name()),
                _ => format!("untyped complex constant (0 + {source})"),
            };
            self.constant_error = Some(format!(
                "{}: invalid argument: {source} ({desc}) cannot be ordered",
                s.file.positions.position(x.pos())
            ));
            return None;
        }
        Some(Operand {
            expr: x,
            typ,
            value,
            kind,
        })
    }

    fn coerce_ordered(
        &mut self,
        s: Scope<'a>,
        a: &mut Operand<'a>,
        t: ConstantType<'a>,
    ) -> Option<()> {
        if a.typ.is_some() {
            return Some(());
        }
        if let Some(base @ ("float32" | "float64")) = t.basic(self.e)
            && let Some(value) = a.value.take()
        {
            a.value = Some(value.converted(Some(base))?);
        }
        if let Some(Constant::Num(n)) = &a.value
            && let Some(base) = t.basic(self.e)
            && !matches!(base, "float32" | "float64")
        {
            let bits = self.e.target.basic(base)?.size * 8;
            let signed = base.starts_with("int") || base == "rune";
            if let Err(reason) = n.representable(bits, signed) {
                let source = go_expression(s, a.expr);
                let value = n.diagnostic();
                let desc = constant_description(None, a.kind, &value, &source);
                self.constant_error = Some(format!(
                    "{}: {source} ({desc}) {reason} {}",
                    s.file.positions.position(a.expr.pos()),
                    t.name()
                ));
                return None;
            }
        }
        Some(())
    }

    pub(super) fn extremum(
        &mut self,
        s: Scope<'a>,
        call: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        let Expr::Call {
            args, fun, rparen, ..
        } = call
        else {
            return None;
        };
        let Some((first, rest)) = args.split_first() else {
            self.constant_error = Some(format!(
                "{}: invalid operation: not enough arguments for {} (expected 1, found 0)",
                s.file.positions.position(*rparen),
                go_expression(s, call)
            ));
            return None;
        };
        let order = if basic(fun.unparen()) == Some("min") {
            Ordering::Less
        } else {
            Ordering::Greater
        };
        let mut current = self.ordered_argument(s, first, i, seen)?;
        for expr in rest {
            let mut next = self.ordered_argument(s, expr, i, seen)?;
            if (current.kind == "string") != (next.kind == "string")
                || matches!((current.typ,next.typ),(Some(a),Some(b)) if identity(a.name())!=identity(b.name()))
            {
                self.constant_error = Some(format!(
                    "{}: invalid argument: mismatched types {} (previous argument) and {} (type of {})",
                    s.file.positions.position(expr.pos()),
                    current.type_name(),
                    next.type_name(),
                    go_expression(s, expr)
                ));
                return None;
            }
            let typ = current.typ.or(next.typ);
            if let Some(t) = typ {
                self.coerce_ordered(s, &mut current, t)?;
                self.coerce_ordered(s, &mut next, t)?;
            }
            let floating = typ.map_or(current.kind == "float" || next.kind == "float", |t| {
                matches!(t.basic(self.e), Some("float32" | "float64"))
            });
            let rune = current.kind == "rune" || next.kind == "rune";
            match next.compare(&current) {
                Some(cmp) if cmp == order => current = next,
                None => current.value = None,
                _ => {}
            }
            current.typ = typ;
            if let Some(Constant::Num(n)) = &mut current.value {
                n.float = floating;
                current.kind = if floating {
                    "float"
                } else if rune {
                    "rune"
                } else {
                    "int"
                };
            }
        }
        if current.value.is_none() {
            self.constant_error = Some(format!(
                "{}: {} (value of type {}) is not constant",
                s.file.positions.position(call.pos()),
                go_expression(s, call),
                current.type_name()
            ));
        }
        Some((current.value?, current.typ))
    }
}
