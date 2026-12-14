//! Go 1.26 permits new(expr). An untyped argument must first fit its default type.
use super::{BTreeSet, Context, Expr, assign};

impl Context<'_> {
    pub(super) fn new_value(&mut self, call: &Expr) {
        let Expr::Call { args, .. } = call else {
            return;
        };
        let arg = &args[0];
        let ty = self.ty(call);
        let Some(mut value) = ty.at(arg).single(&mut BTreeSet::new()) else {
            self.file.assignment(self.e, self.pkg, arg, 1, self.errors);
            return;
        };
        if let Err((pos, msg)) = value.instantiate_without_target(self.file) {
            self.error(pos, msg);
        } else if value.untyped == Some("nil") {
            self.error(arg.pos(), "use of untyped nil in argument to new");
        } else {
            match assign::check(&ty, &value, &value.ty) {
                Ok(errors) => self.report(errors),
                Err((pos, msg)) => return self.error(pos, msg),
            }
            if self.file.go_minor(self.pkg).is_some_and(|v| v < 26) {
                self.error(
                    call.pos(),
                    format!("new({}) requires go1.26 or later", assign::source(&ty, arg)),
                );
            }
        }
    }
}
