//! Type assertions in package initializers (go/types.expr and assertableTo).
use super::{Context, Expr, methods};

impl Context<'_> {
    pub(in super::super) fn assertion(&mut self, expr: &Expr, type_errors: Vec<String>) -> bool {
        let Expr::TypeAssert { x, typ, .. } = expr else {
            unreachable!("expected a type assertion")
        };
        let base = match self.standalone_operand(x, "value") {
            Ok(Some(base)) => base,
            Ok(None) => return false,
            Err(msg) => {
                self.errors.push(msg);
                return false;
            }
        };
        let Some(t) = typ else {
            self.error(expr.pos(), "use of .(type) outside type switch");
            return false;
        };
        if base.ty.invalid_type() {
            return false;
        }
        if base.ty.bound().is_some() {
            let operand = base.operand(&self.ty(expr));
            self.error(
                x.pos(),
                format!(
                    "invalid operation: cannot use type assertion on type parameter value {operand}"
                ),
            );
            return false;
        }
        if !base.ty.underlying().interface() {
            let operand = base.operand(&self.ty(expr));
            self.error(
                x.pos(),
                format!("invalid operation: {operand} is not an interface"),
            );
            return false;
        }
        // The asserted type is reached only after validating the interface.
        if !type_errors.is_empty() {
            self.errors.extend(type_errors);
            return false;
        }
        let target = self.ty(t);
        if target.invalid_type() {
            return false;
        }
        // Interface targets are checked at run time, even if methods conflict.
        if !target.underlying().interface()
            && let Some(reason) = methods::missing(&target, &base.ty.set().methods)
        {
            self.error(
                expr.pos(),
                format!(
                    "impossible type assertion: {}\n\t{} does not implement {} {reason}",
                    self.file.operand_text(expr),
                    target.text(),
                    base.ty.text()
                ),
            );
        }
        // Go retains T and the optional second result after a method mismatch.
        true
    }
}
