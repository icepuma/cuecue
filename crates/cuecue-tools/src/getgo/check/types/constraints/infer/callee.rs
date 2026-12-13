//! go/types.callExpr checks the function before evaluating its arguments.
use super::{Context, Expr};

impl Context<'_> {
    // An unresolved callee still needs argument name resolution. A known
    // non-function ends the call immediately, even when its arguments are bad.
    pub(in super::super) fn callee(&mut self, expr: &Expr) -> bool {
        let Expr::Call { fun, .. } = expr else {
            return true;
        };
        let arg = match self.checked_operand(fun, "value or type") {
            Ok(Some(arg)) => arg,
            Ok(None) => return true,
            Err(msg) => {
                self.errors.push(msg);
                return true;
            }
        };
        if arg.ty.signature.is_some() || arg.ty.invalid_type() {
            return true;
        }
        match arg.ty.underlying().x {
            Expr::FuncType(_) => return true,
            // An undefined type name has its own diagnostic.
            Expr::Ident(id) if arg.untyped.is_none() && self.e.target.basic(&id.name).is_none() => {
                return true;
            }
            _ => {}
        }
        self.error(
            fun.pos(),
            format!(
                "invalid operation: cannot call {}: {} is not a function",
                arg.operand(&self.ty(expr)),
                arg.type_name()
            ),
        );
        false
    }
}
