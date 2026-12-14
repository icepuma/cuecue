//! Go 1.26 permits new(expr). An untyped argument must first fit its default type.
use super::{Context, Expr, assign};

impl Context<'_> {
    pub(super) fn new_value(&mut self, call: &Expr, arg: &Expr) -> bool {
        let ty = self.ty(call);
        let mut value = match self.single_operand(arg, "value or type") {
            Ok(Some(value)) => value,
            Ok(None) => return false,
            Err(err) => {
                self.errors.push(err);
                return false;
            }
        };
        if let Err((pos, msg)) = value.instantiate_without_target(self.file) {
            self.error(pos, msg);
            return false;
        }
        if value.invalid_identifier() {
            return false;
        }
        if value.untyped == Some("nil") {
            self.error(arg.pos(), "use of untyped nil in argument to new");
            return false;
        }
        match assign::check_value(&ty, &value, &value.ty, || "argument to new".into()) {
            Ok(errors) => self.report(errors),
            Err((pos, msg)) => {
                self.error(pos, msg);
                return false;
            }
        }
        // A language version error leaves the pointer type usable by the caller.
        if self.file.go_minor(self.pkg).is_some_and(|v| v < 26) {
            self.error(
                call.pos(),
                format!("new({}) requires go1.26 or later", assign::source(&ty, arg)),
            );
        }
        true
    }
}
