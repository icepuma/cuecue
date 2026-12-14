//! unsafe.Offsetof looks up a field without taking the receiver's address.
use super::{Context, Expr, Mode, Selection};

impl Context<'_> {
    pub(super) fn offset(&mut self, arg: &Expr) -> bool {
        let Expr::Selector { x, sel } = arg.unparen() else {
            self.error(
                arg.pos(),
                format!(
                    "invalid argument: {} is not a selector expression",
                    self.file.operand_text(arg)
                ),
            );
            return false;
        };
        let mut base = match self.standalone_operand(x, "value") {
            Ok(Some(base)) => base,
            Ok(None) => return false,
            Err(msg) => {
                self.errors.push(msg);
                return false;
            }
        };
        if base.ty.invalid_type() {
            return false;
        }
        // go/types.derefStructPtr permits a pointer to the outer struct.
        // A pointer on the path through embedded fields has no fixed offset.
        let u = base.ty.underlying();
        if let Expr::Star { x, .. } = u.x {
            let pointee = u.at(x);
            if matches!(pointee.underlying().x, Expr::StructType { .. }) {
                base.ty = pointee;
            }
        }
        base.mode = Mode::Value;
        let name = &sel.name;
        let (pos, reason) = match base.select(name, &self.pkg.import_path) {
            Some(Selection::Field(_, _, false)) if name != "_" => return true,
            Some(Selection::Field(_, _, true)) if name != "_" => (
                x.pos(),
                format!(
                    "field {name} is embedded via a pointer in {}",
                    base.type_name()
                ),
            ),
            Some(Selection::Method(_)) => (
                arg.pos(),
                format!("{} is a method value", self.file.operand_text(arg)),
            ),
            _ => (
                x.pos(),
                format!("{} has no single field {name}", base.type_name()),
            ),
        };
        self.error(pos, format!("invalid argument: {reason}"));
        false
    }
}
