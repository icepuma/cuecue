//! go/types.builtin checks for the compiler-defined unsafe package.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Ty, assign, values::basic};

impl<'a> Ty<'a> {
    // A parameter has no fixed size, but its pointer, channel or slice
    // element can be concrete. Use the same type as the checker.
    pub(in crate::getgo) fn layout_element(&self) -> Option<Self> {
        let mut seen = BTreeSet::new();
        if let Expr::Call { fun, args, .. } = self.x {
            return self.unsafe_element(self.file.unsafe_builtin(fun)?, args, &mut seen);
        }
        let result = self.single(&mut seen)?.ty;
        if matches!(self.x, Expr::Slice { .. }) {
            // Slicing an array produces a new []E. Slicing a type
            // parameter with a slice or string constraint retains T.
            let Expr::ArrayType { len: None, elt, .. } = result.x else {
                return None;
            };
            return Some(result.at(elt));
        }
        Some(result)
    }

    fn unsafe_element(
        &self,
        name: &str,
        args: &'a [Expr],
        seen: &mut BTreeSet<*const Expr>,
    ) -> Option<Self> {
        let first = self.at(args.first()?).values(seen)?.into_iter().next()?;
        let u = first.ty.common_under(|_| Ok(())).ok()?;
        match (name, u.x) {
            ("Slice", Expr::Star { x, .. }) => Some(u.at(x)),
            ("SliceData", Expr::ArrayType { len: None, elt, .. }) => Some(u.at(elt)),
            _ => None,
        }
    }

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
            "Slice" => self.unsafe_element(name, args, seen)?.slice(),
            "SliceData" => self.unsafe_element(name, args, seen)?.pointer(),
            _ => return None,
        })
    }

    pub(super) fn unsafe_call(
        &self,
        name: &str,
        args: &[Actual<'_>],
    ) -> super::builtin::BuiltinResult<Vec<Diagnostic>> {
        let arg = &args[0];
        let context = || format!("argument to unsafe.{name}");
        let ty = |kind| self.at(basic(kind).expect("predeclared type"));
        match name {
            "Sizeof" | "Alignof" => {
                if arg.untyped == Some("nil") {
                    return Err(Some((
                        arg.x.pos(),
                        format!("use of untyped nil in {}", context()),
                    )));
                }
                return Ok(assign::check_value(self, arg, &arg.ty, context)?);
            }
            "Slice" | "SliceData" => {
                let u = arg.ty.common_under(|_| Ok(())).ok();
                let expected = match (name, u.as_ref().map(|t| t.x)) {
                    ("Slice", Some(Expr::Star { .. }))
                    | ("SliceData", Some(Expr::ArrayType { len: None, .. })) => None,
                    ("Slice", _) => Some("pointer"),
                    _ => Some("slice"),
                };
                if let Some(kind) = expected {
                    return Err((!arg.ty.invalid_description()).then(|| {
                        (
                            arg.x.pos(),
                            format!("invalid argument: {} is not a {kind}", arg.operand(self)),
                        )
                    }));
                }
            }
            _ if arg.ty.invalid_description() => return Err(None),
            "Add" => {
                assign::check_value(self, arg, &ty("unsafe.Pointer"), context)?;
            }
            "String" => {
                assign::check_value(self, arg, &ty("byte").pointer(), context)?;
            }
            "StringData" => return Ok(assign::check_value(self, arg, &ty("string"), context)?),
            _ => unreachable!("unknown unsafe built-in"),
        }
        if let Some(length) = args.get(1) {
            if length.ty.invalid_description() {
                return Err(None);
            }
            return Ok(self.unsafe_length(length, name == "Add")?);
        }
        Ok(Vec::new())
    }
}

impl Context<'_> {
    // Even in a variable declaration the compiler checks the result fits
    // in the signed 64-bit size used by go/types.
    pub(super) fn check_layout(&mut self, call: &Expr) -> bool {
        if let Err(err) = self.e.is_constant(&self.ty(call), self.inherited, call) {
            self.errors.extend(err.diagnostic);
            return false;
        }
        true
    }
}

impl Ty<'_> {
    pub(in crate::getgo) fn layout_operand(&self, x: &Expr) -> String {
        let text = self.file.operand_text(x);
        match self.single(&mut BTreeSet::new()) {
            Some(arg) => format!("{text} ({})", arg.description()),
            None => text,
        }
    }
}
