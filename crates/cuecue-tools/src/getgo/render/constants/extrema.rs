//! Constant min and max follow go/types' ordered argument matching. The
//! chosen operand supplies the value, but all operands determine its type.
use super::{BTreeSet, Constant, ConstantType, Expr, Operand, Scope, Writer, basic};
use std::cmp::Ordering;

impl Operand<'_> {
    fn compare(&self, other: &Self) -> Option<Ordering> {
        match (self.value.as_ref()?, other.value.as_ref()?) {
            (Constant::Num(a), Constant::Num(b)) => Some(a.compare(b)),
            (Constant::Str(a), Constant::Str(b)) => Some(a.cmp(b)),
            _ => None,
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
        let arg = self.argument(s, x, i, seen)?;
        let kind = arg.kind;
        let typ = arg.typ;
        if !matches!(kind, "string" | "int" | "rune" | "float") {
            let source = s.file.expression(x);
            let desc = match &arg.value {
                Some(v) => v.description(typ, &source),
                None => format!("value of type {}", typ?.name()),
            };
            self.constant_error = Some(format!(
                "{}: invalid argument: {source} ({desc}) cannot be ordered",
                s.file.positions.position(x.pos())
            ));
            return None;
        }
        Some(arg)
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
                s.file.expression(call)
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
                || matches!((current.typ,next.typ),(Some(a),Some(b)) if a.identity(self.e)!=b.identity(self.e))
            {
                self.constant_error = Some(format!(
                    "{}: invalid argument: mismatched types {} (previous argument) and {} (type of {})",
                    s.file.positions.position(expr.pos()),
                    current.type_name(),
                    next.type_name(),
                    s.file.expression(expr)
                ));
                return None;
            }
            let typ = current.typ.or(next.typ);
            if let Some(t) = typ {
                self.coerce(s, &mut current, t)?;
                self.coerce(s, &mut next, t)?;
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
        if current.value.is_none() && self.require_constant {
            self.constant_error = Some(format!(
                "{}: {} (value of type {}) is not constant",
                s.file.positions.position(call.pos()),
                s.file.expression(call),
                current.type_name()
            ));
        }
        Some((current.value?, current.typ))
    }
}
