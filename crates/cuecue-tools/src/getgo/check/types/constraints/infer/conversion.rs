//! Explicit conversions follow go/types.convertibleTo. Constant conversions
//! use the same target widths and rounding as exported Go constants.
use super::{BTreeSet, Context, Expr, Ty, assign, token};
use crate::getgo::render::numeric;

impl Context<'_> {
    pub(in super::super) fn conversion(&mut self, call: &Expr) -> bool {
        let Expr::Call {
            fun,
            args,
            ellipsis,
            rparen,
            ..
        } = call
        else {
            return false;
        };
        let target = self.ty(fun);
        let arg = match args.as_slice() {
            [] => {
                self.error(
                    *rparen,
                    format!("missing argument in conversion to {}", target.text()),
                );
                return false;
            }
            [one] if *ellipsis != token::NO_POS => {
                self.error(
                    one.pos(),
                    format!("invalid use of ... in conversion to {}", target.text()),
                );
                return false;
            }
            [one] => one,
            [.., last] => {
                self.error(
                    last.pos(),
                    format!("too many arguments in conversion to {}", target.text()),
                );
                return false;
            }
        };
        if target.invalid_type() {
            return false;
        }
        match self
            .e
            .is_constant(self.pkg, self.iota, self.inherited, self.file, call)
        {
            Ok(true) => return true,
            Err(msg) => {
                self.errors.push(msg);
                return false;
            }
            Ok(false) => {}
        }
        let Some(values) = self.ty(arg).values(&mut BTreeSet::new()) else {
            return false;
        };
        let [value] = values.as_slice() else {
            self.error(arg.pos(), target.multiple_values(arg, &values));
            return false;
        };
        let dest = target.underlying();
        if dest.interface() {
            let set = dest.set();
            if set.comparable || set.terms.is_some() {
                self.error(call.pos(), format!("cannot use interface {} in conversion (contains specific type constraints or is comparable)",target.text()));
                return false;
            }
            if let Some(kind) = value.untyped
                && let Some((text, Some(_))) = self.e.argument_constant(
                    self.pkg,
                    self.iota,
                    self.file,
                    arg,
                    Some(&value.ty.key()),
                )
            {
                let desc =
                    assign::constant(&self.file.expression(arg), &text, Some(kind), &value.ty);
                self.error(arg.pos(), format!("{desc} overflows {}", value.ty.text()));
                return false;
            }
        }
        let actual = &value.ty;
        let mut cause = String::new();
        let desc = if value.untyped == Some("nil") {
            if assign::nilable(&dest) {
                return true;
            }
            "nil".into()
        } else {
            let failure = assign::failure(actual, &target);
            let untyped_number = value.untyped.and_then(super::values::rank).is_some();
            if failure.is_none()
                || actual.convertible(&target, &mut cause)
                || untyped_number && super::binary::number(&dest.key())
            {
                if untyped_number {
                    let final_type = if dest.interface() { actual } else { &target };
                    self.report(target.update_expr_type(arg, final_type));
                }
                return true;
            }
            if cause.is_empty() && value.untyped.is_none() {
                cause = failure.unwrap_or_default();
            }
            let source = assign::source(&target, arg);
            if let Some((text, _)) = self
                .e
                .argument_constant(self.pkg, self.iota, self.file, arg, None)
            {
                assign::constant(&source, &text, value.untyped, actual)
            } else {
                format!("{source} ({})", value.description())
            }
        };
        self.error(
            arg.pos(),
            format!("cannot convert {desc} to type {}{cause}", target.text()),
        );
        false
    }
}

impl Ty<'_> {
    fn string_slice(&self) -> bool {
        matches!(self.x,Expr::ArrayType { len:None,elt,.. } if matches!(self.at(elt).underlying().key().as_str(),"uint8"|"int32"))
    }

    fn convertible(&self, target: &Self, cause: &mut String) -> bool {
        let from = self.underlying();
        let to = target.underlying();
        let a = from.conversion_key();
        let b = to.conversion_key();
        if a == b || numeric(&a) && numeric(&b) {
            return true;
        }
        let complex = |n: &str| matches!(n, "complex64" | "complex128");
        if complex(&a) && complex(&b) {
            return true;
        }
        if b == "string" {
            return from.string_slice()
                || numeric(&a) && !matches!(a.as_str(), "float32" | "float64");
        }
        if a == "string" {
            return to.string_slice();
        }
        let pointer = |ty: &Self| matches!(ty.x, Expr::Star { .. }) && ty.signature.is_none();
        if (a == "unsafe.Pointer" && (pointer(&to) || b == "uintptr"))
            || (b == "unsafe.Pointer" && (pointer(&from) || a == "uintptr"))
        {
            return true;
        }
        if let (Expr::Star { x, .. }, Expr::Star { x: y, .. }) = (from.x, to.x)
            && self.expand(true).named().is_none()
            && target.expand(true).named().is_none()
            && pointer(&from)
            && pointer(&to)
        {
            return from.at(x).underlying().conversion_key()
                == to.at(y).underlying().conversion_key();
        }
        if let Expr::ArrayType { len: None, elt, .. } = from.x {
            let (array, minimum, kind) = match to.x {
                Expr::Star { x, .. } => (to.at(x).underlying(), 17, "array pointer"),
                _ => (to, 20, "array"),
            };
            if let Expr::ArrayType {
                len: Some(_),
                elt: other,
                ..
            } = array.x
                && from.at(elt).key() == array.at(other).key()
            {
                if target
                    .file
                    .go_minor(target.pkg)
                    .is_some_and(|v| v < minimum)
                {
                    *cause =
                        format!(": conversion of slice to {kind} requires go1.{minimum} or later");
                    return false;
                }
                return true;
            }
        }
        false
    }
}
