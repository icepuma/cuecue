//! Explicit conversions follow go/types.convertibleTo. Constant conversions
//! use the same target widths and rounding as exported Go constants.
use super::{BTreeSet, Context, Expr, Ty, assign, token};
use crate::getgo::render::numeric;

impl Context<'_> {
    pub(in super::super) fn conversion(&mut self, call: &Expr) {
        let Expr::Call {
            fun,
            args,
            ellipsis,
            rparen,
            ..
        } = call
        else {
            return;
        };
        let target = self.ty(fun);
        let arg = match args.as_slice() {
            [] => {
                return self.error(
                    *rparen,
                    format!("missing argument in conversion to {}", target.text()),
                );
            }
            [one] if *ellipsis != token::NO_POS => {
                return self.error(
                    one.pos(),
                    format!("invalid use of ... in conversion to {}", target.text()),
                );
            }
            [one] => one,
            [.., last] => {
                return self.error(
                    last.pos(),
                    format!("too many arguments in conversion to {}", target.text()),
                );
            }
        };
        if target.invalid_type() {
            return;
        }
        match self.e.constant_conversion(self.pkg, self.file, call) {
            Ok(true) => return,
            Err(msg) => {
                self.errors.push(msg);
                return;
            }
            Ok(false) => {}
        }
        let Some(values) = self.ty(arg).values(&mut BTreeSet::new()) else {
            return;
        };
        let [value] = values.as_slice() else {
            let types = values
                .iter()
                .map(|v| v.ty.text())
                .collect::<Vec<_>>()
                .join(", ");
            self.error(
                arg.pos(),
                format!(
                    "multiple-value {} (value of type ({types})) in single-value context",
                    self.file.expression(arg)
                ),
            );
            return;
        };
        let dest = target.underlying();
        if dest.interface() {
            let set = dest.set();
            if set.comparable || set.terms.is_some() {
                self.error(call.pos(), format!("cannot use interface {} in conversion (contains specific type constraints or is comparable)",target.text()));
                return;
            }
            if let Some(kind) = value.untyped
                && let Some((text, Some(_))) =
                    self.e
                        .argument_constant(self.pkg, self.file, arg, Some(&value.ty.key()))
            {
                let desc =
                    assign::constant(&self.file.expression(arg), &text, Some(kind), &value.ty);
                self.error(arg.pos(), format!("{desc} overflows {}", value.ty.text()));
                return;
            }
        }
        let actual = &value.ty;
        let mut cause = String::new();
        let desc = if value.untyped == Some("nil") {
            if assign::nilable(&dest) {
                return;
            }
            "nil".into()
        } else {
            let Some(reason) = assign::failure(actual, &target) else {
                return;
            };
            if actual.convertible(&target) {
                return;
            }
            let source = assign::source(&target, arg);
            if let Some((text, _)) = self.e.argument_constant(self.pkg, self.file, arg, None) {
                assign::constant(&source, &text, value.untyped, actual)
            } else {
                cause = reason;
                format!("{source} ({})", value.description())
            }
        };
        self.error(
            arg.pos(),
            format!("cannot convert {desc} to type {}{cause}", target.text()),
        );
    }
}

impl<'a> Ty<'a> {
    fn string_slice(&self) -> bool {
        matches!(self.x,Expr::ArrayType { len:None,elt,.. } if matches!(self.at(elt).underlying().key().as_str(),"uint8"|"int32"))
    }

    fn identical_ignoring_tags(&self, other: &Self) -> bool {
        if self.key() == other.key() {
            return true;
        }
        let (Expr::StructType { fields: a, .. }, Expr::StructType { fields: b, .. }) =
            (self.x, other.x)
        else {
            return false;
        };
        let fields = |list: &'a super::FieldList| {
            list.list.iter().flat_map(|f| {
                let names = f
                    .names
                    .iter()
                    .map(|n| Some(n.name.as_str()))
                    .chain(f.names.is_empty().then_some(None));
                names.zip(std::iter::repeat(f.typ.as_ref()))
            })
        };
        a.num_fields() == b.num_fields() && fields(a).zip(fields(b)).all(|((n,x),(m,y))|{
            n == m && (n.is_none_or(crate::getgo::exported) || self.pkg.import_path==other.pkg.import_path)
            && matches!((x,y),(Some(x),Some(y)) if self.at(x).identical_ignoring_tags(&other.at(y)))
        })
    }

    fn convertible(&self, target: &Self) -> bool {
        let from = self.underlying();
        let to = target.underlying();
        let a = from.key();
        let b = to.key();
        if from.identical_ignoring_tags(&to) || numeric(&a) && numeric(&b) {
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
            return from
                .at(x)
                .underlying()
                .identical_ignoring_tags(&to.at(y).underlying());
        }
        if let Expr::ArrayType { len: None, elt, .. } = from.x {
            let array = match to.x {
                Expr::Star { x, .. } => to.at(x).underlying(),
                _ => to,
            };
            if let Expr::ArrayType {
                len: Some(_),
                elt: other,
                ..
            } = array.x
            {
                return from.at(elt).key() == array.at(other).key();
            }
        }
        false
    }
}
