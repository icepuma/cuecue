//! go/types.builtin checks for the compiler-defined unsafe package.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Ty, assign, values::basic};

impl<'a> Ty<'a> {
    pub(super) fn unsafe_result(
        &self,
        name: &str,
        args: &'a [Expr],
        seen: &mut BTreeSet<*const Expr>,
    ) -> Option<Self> {
        Some(match name {
            "Sizeof" | "Alignof" | "Offsetof" => self.at(basic("uintptr")?),
            "Pointer" | "Add" => self.at(basic("unsafe.Pointer")?),
            "String" => self.at(basic("string")?),
            "StringData" => self.at(basic("byte")?).pointer(),
            "Slice" | "SliceData" => {
                let first = self.at(args.first()?).values(seen)?.into_iter().next()?;
                let u = first.ty.underlying();
                match (name, u.x) {
                    ("Slice", Expr::Star { x, .. }) => u.at(x).slice(),
                    ("SliceData", Expr::ArrayType { len: None, elt, .. }) => u.at(elt).pointer(),
                    _ => return None,
                }
            }
            _ => return None,
        })
    }

    pub(super) fn unsafe_call(
        &self,
        name: &str,
        args: &[Actual<'_>],
    ) -> Result<Vec<Diagnostic>, Diagnostic> {
        let arg = &args[0];
        let context = || format!("argument to unsafe.{name}");
        let ty = |kind| self.at(basic(kind).expect("predeclared type"));
        match name {
            "Sizeof" | "Alignof" => {
                if arg.untyped == Some("nil") {
                    return Err((arg.x.pos(), format!("use of untyped nil in {}", context())));
                }
                return assign::check_value(self, arg, &arg.ty, context);
            }
            "Slice" | "SliceData" => {
                let u = arg.ty.underlying();
                let expected = match (name, u.x) {
                    ("Slice", Expr::Star { .. })
                    | ("SliceData", Expr::ArrayType { len: None, .. }) => None,
                    ("Slice", _) => Some("pointer"),
                    _ => Some("slice"),
                };
                if let Some(kind) = expected {
                    return Err((
                        arg.x.pos(),
                        format!("invalid argument: {} is not a {kind}", arg.operand(self)),
                    ));
                }
            }
            "Add" => {
                assign::check_value(self, arg, &ty("unsafe.Pointer"), context)?;
            }
            "String" => {
                assign::check_value(self, arg, &ty("byte").pointer(), context)?;
            }
            "StringData" => return assign::check_value(self, arg, &ty("string"), context),
            _ => unreachable!("unknown unsafe built-in"),
        }
        if let Some(length) = args.get(1) {
            return self.unsafe_length(length, name == "Add");
        }
        Ok(Vec::new())
    }
}

impl Context<'_> {
    // Even in a variable declaration the compiler checks the result fits
    // in the signed 64-bit size used by go/types.
    pub(super) fn check_layout(&mut self, call: &Expr) -> bool {
        if let Err(msg) = self
            .e
            .is_constant(self.pkg, self.iota, self.inherited, self.file, call)
        {
            self.errors.push(msg);
            return false;
        }
        true
    }
}

impl crate::getgo::Extractor<'_> {
    pub(in crate::getgo) fn layout_operand(
        &self,
        pkg: &crate::getgo::Package,
        file: &crate::getgo::File,
        x: &Expr,
        iota: usize,
    ) -> String {
        let invalid = BTreeSet::new();
        let site = Ty {
            iota,
            ..Ty::new(self, pkg, file, x, &invalid)
        };
        let text = file.operand_text(x);
        match site.single(&mut BTreeSet::new()) {
            Some(arg) => format!("{text} ({})", arg.description()),
            None => text,
        }
    }
}
