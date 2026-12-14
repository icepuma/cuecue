//! Explicit conversions follow go/types.convertibleTo. Constant conversions
//! use the same target widths and rounding as exported Go constants.
use super::{Actual, Context, Expr, Ty, assign, token};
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
        if target.bound().is_none() {
            match self.e.is_constant(&self.ty(call), self.inherited, call) {
                Ok(true) => return true,
                Err(err) => {
                    self.errors.extend(err.diagnostic);
                    return false;
                }
                Ok(false) => {}
            }
        }
        let mut value = match self.single_operand(arg, "value") {
            Ok(Some(value)) => value,
            Ok(None) => return false,
            Err(error) => {
                self.errors.push(error);
                return false;
            }
        };
        if let Err((pos, msg)) = value.instantiate_for(self.file, Some(&target), "conversion") {
            self.error(pos, msg);
            return false;
        }
        let dest = target.underlying();
        if dest.interface() {
            let set = dest.set();
            if set.comparable || set.terms.is_some() {
                self.error(call.pos(), format!("cannot use interface {} in conversion (contains specific type constraints or is comparable)",target.text()));
                return false;
            }
            if let Some(msg) = value.default_overflow(&target) {
                self.error(arg.pos(), msg);
                return false;
            }
        }
        let actual = &value.ty;
        let mut cause = String::new();
        let desc = if target.bound().is_some()
            && let Some((text, _)) = self.e.argument_constant(&target, arg, None)
        {
            // Conversion to a parameter never yields a constant, even
            // when its argument is a constant. Go reports both modes.
            match value.constant_conversion(&target, &text) {
                Ok(()) => {
                    if let Some(msg) = value.default_overflow(&target) {
                        self.error(arg.pos(), msg);
                    }
                    return true;
                }
                Err(why) => cause = format!(": {why}"),
            }
            format!("{} ({})", value.source(&target), value.description())
        } else {
            let nil = value.untyped == Some("nil");
            let failure = if nil {
                (!assign::nilable(&dest)).then(String::new)
            } else {
                assign::failure(actual, &target)
            };
            let untyped_number = value.untyped.and_then(super::values::rank).is_some();
            let valid = if let Some(reason) = failure {
                if value.untyped.is_none() {
                    cause = reason;
                }
                if actual.bound().is_some() || target.bound().is_some() {
                    value.parameter_conversion(&target, &mut cause)
                } else {
                    !nil && (actual.convertible(&target, &mut cause)
                        || untyped_number && super::binary::number(&dest.key()))
                }
            } else {
                true
            };
            if valid {
                if untyped_number {
                    let final_type = if dest.interface() { actual } else { &target };
                    self.report(target.update_expr_type(arg, final_type));
                }
                return true;
            }
            value.operand(&target)
        };
        self.error(
            arg.pos(),
            format!("cannot convert {desc} to type {}{cause}", target.text()),
        );
        false
    }
}

impl Actual<'_> {
    // When the result cannot be a constant, go/types.updateExprType
    // checks the untyped argument against its own default type.
    fn default_overflow(&self, target: &Ty<'_>) -> Option<String> {
        let kind = self.untyped?;
        let (text, _) = target
            .e
            .argument_constant(target, self.x, Some(&self.ty.key()))
            .filter(|(_, err)| err.is_some())?;
        let desc = assign::constant(
            &target.file.operand_text(self.x),
            &text,
            Some(kind),
            &self.ty,
        );
        Some(format!("{desc} overflows {}", self.ty.text()))
    }

    fn constant_conversion(&self, target: &Ty<'_>, text: &str) -> Result<(), String> {
        let src = self.ty.underlying().key();
        for u in target.underlying_types() {
            if u.bound().is_some() {
                return Err(format!("{} does not contain specific types", target.text()));
            }
            let dst = u.key();
            if src == "string" && u.string_slice()
                || dst == "string" && self.ty.all_integer()
                || src == dst && matches!(src.as_str(), "string" | "bool")
            {
                continue;
            }
            if super::binary::number(&src) && super::binary::number(&dst) {
                if let Some((_, None)) = target.e.argument_constant(target, self.x, Some(&dst)) {
                    continue;
                }
                if self.ty.all_integer() && u.all_integer() {
                    return Err(format!(
                        "constant {text} overflows {} (in {})",
                        u.text(),
                        target.text()
                    ));
                }
            }
            return Err(format!(
                "cannot convert {} to type {} (in {})",
                self.operand(target),
                u.text(),
                target.text()
            ));
        }
        Ok(())
    }

    // Every source term must convert to every target term. Keep named
    // types for assignment, and preserve the original assignment cause.
    fn parameter_conversion(&self, target: &Ty<'_>, cause: &mut String) -> bool {
        let from = self.ty.conversion_terms();
        let to = target.conversion_terms();
        if from.is_empty() || to.is_empty() {
            return false;
        }
        for a in &from {
            for b in &to {
                if self.untyped == Some("nil") {
                    if assign::nilable(&b.underlying()) {
                        continue;
                    }
                } else {
                    let Some(reason) = assign::failure(a, b) else {
                        continue;
                    };
                    if !reason.is_empty() {
                        *cause = reason;
                    }
                    if a.convertible(b, cause) {
                        continue;
                    }
                }
                let src = match self.untyped {
                    Some(kind) => format!("untyped {kind}"),
                    None => a.conversion_term(&self.ty),
                };
                let dst = b.conversion_term(target);
                let mut why = format!(": cannot convert {src} to type {dst}");
                if let Some(detail) = cause.strip_prefix(": ") {
                    why.push_str("\n\t");
                    why.push_str(detail);
                }
                *cause = why;
                return false;
            }
        }
        true
    }
}

impl Ty<'_> {
    fn conversion_terms(&self) -> Vec<Self> {
        match self.bound() {
            Some(bound) => bound
                .set()
                .terms
                .into_iter()
                .flatten()
                .map(|t| t.ty)
                .collect(),
            None => vec![self.clone()],
        }
    }

    fn conversion_term(&self, original: &Self) -> String {
        if original.bound().is_some() {
            format!("{} (in {})", self.text(), original.text())
        } else {
            self.text()
        }
    }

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
            && !assign::named(&self.expand(true))
            && !assign::named(&target.expand(true))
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
