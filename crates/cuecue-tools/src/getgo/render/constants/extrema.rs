//! Fold min and max after the declaration checker matches argument types.
use super::{BTreeSet, Constant, ConstantType, Expr, Scope, Writer, basic};

impl Constant {
    pub(super) fn preferred_to(&self, other: &Self, name: &str) -> bool {
        let order = match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.compare(b),
            (Self::Str(a), Self::Str(b)) => a.cmp(b),
            _ => return false,
        };
        if name == "min" {
            order.is_lt()
        } else {
            order.is_gt()
        }
    }
}

impl<'a> Writer<'a> {
    pub(super) fn extremum(
        &mut self,
        s: Scope<'a>,
        call: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        let Expr::Call { args, fun, .. } = call else {
            return None;
        };
        let name = basic(fun.unparen())?;
        let (first, rest) = args.split_first()?;
        let (mut current, mut typ) = self.evaluate(s, first, i, seen)?;
        for expr in rest {
            let (mut next, t) = self.evaluate(s, expr, i, seen)?;
            // Round at the first typed argument and before each comparison.
            if let Some(target) = typ.or(t) {
                let base = target.basic(self.e);
                if typ.is_none() {
                    current = current.converted(base)?;
                }
                if t.is_none() {
                    next = next.converted(base)?;
                }
                typ = Some(target);
            } else if let (Constant::Num(a), Constant::Num(b)) = (&mut current, &mut next) {
                a.float |= b.float;
                b.float = a.float;
            }
            if next.preferred_to(&current, name) {
                current = next;
                // Go carries the winning operand's alias into the schema.
                typ = t.or(typ);
            }
        }
        Some((current, typ))
    }
}
