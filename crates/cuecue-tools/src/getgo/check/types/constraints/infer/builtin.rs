//! go/types.builtin checks the result count of a single multi-valued argument.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Ty, arity, assign, token};

impl Context<'_> {
    pub(in super::super) fn builtin(&mut self, call: &Expr) {
        let Expr::Call {
            fun,
            args,
            rparen,
            ellipsis,
            ..
        } = call
        else {
            return;
        };
        let Some(name) = self.pkg.builtin(fun) else {
            return;
        };
        let spread = *ellipsis != token::NO_POS;
        if spread && name != "append" {
            self.error(
                *ellipsis,
                format!("invalid operation: invalid use of ... with built-in {name}"),
            );
            return;
        }
        let site = self.ty(call);
        let mut actual = Vec::new();
        if name != "new" {
            let mut seen = BTreeSet::new();
            for x in args {
                let Some(values) = site.at(x).values(&mut seen) else {
                    return;
                };
                actual.extend(values.into_iter().map(|arg| Actual { x, ..arg }));
            }
        }
        let found = if name == "new" {
            args.len()
        } else {
            actual.len()
        };
        let expected = if name == "copy" { 2 } else { 1 };
        if found < expected || (found > expected && name != "append") {
            let reason = if found < expected {
                "not enough"
            } else {
                "too many"
            };
            let args = args
                .iter()
                .map(|x| assign::source(&site, x))
                .collect::<Vec<_>>()
                .join(", ");
            let fun = self.file.expression(fun);
            self.error(
                *rparen,
                format!("invalid operation: {reason} arguments for {fun}({args}) (expected {expected}, found {found})"),
            );
            return;
        }
        if name == "new" {
            self.new_value(call);
            return;
        }
        let dst = &actual[0];
        if matches!(name, "len" | "cap") {
            if !dst.ty.has_length(name) {
                let operand = dst.operand(&site);
                self.error(
                    dst.x.pos(),
                    format!("invalid argument: {operand} for built-in {name}"),
                );
            }
            return;
        }
        let diagnostics = site
            .slice_call(name, &actual, spread)
            .unwrap_or_else(|e| vec![e]);
        for (pos, msg) in diagnostics {
            self.error(pos, msg);
        }
    }
}

impl<'a> Ty<'a> {
    fn has_length(&self, name: &str) -> bool {
        let u = self.underlying();
        match u.x {
            Expr::ArrayType { .. } | Expr::ChanType { .. } => true,
            Expr::Star { x, .. } => {
                matches!(u.at(x).underlying().x, Expr::ArrayType { len: Some(_), .. })
            }
            Expr::MapType { .. } => name == "len",
            Expr::Ident(n) => name == "len" && n.name == "string",
            _ => false,
        }
    }

    fn slice_call(
        &self,
        name: &str,
        args: &[Actual<'a>],
        spread: bool,
    ) -> Result<Vec<Diagnostic>, Diagnostic> {
        let dst = &args[0];
        let elem = dst.slice_element(self, name)?;
        if name == "copy" {
            let src = &args[1];
            let other = if src.is_string() {
                if elem.key() == "uint8" {
                    return Ok(Vec::new());
                }
                "byte".to_owned()
            } else {
                let other = src.slice_element(self, name)?;
                if elem.key() == other.key() {
                    return Ok(Vec::new());
                }
                other.text()
            };
            return Err((
                dst.x.pos(),
                format!(
                    "invalid copy: arguments {} and {} have different element types {} and {other}",
                    dst.operand(self),
                    src.operand(self),
                    elem.text()
                ),
            ));
        }
        if spread {
            arity::check(self, &[dst.ty.clone(), elem.clone().variadic()], args)?;
            if elem.key() == "uint8" && args[1].is_string() {
                return Ok(Vec::new());
            }
            assign::check(self, &args[1], &elem.slice())?;
            return Ok(Vec::new());
        }
        Ok(args[1..]
            .iter()
            .filter_map(|arg| assign::check(self, arg, &elem).err())
            .collect())
    }
}

impl<'a> Actual<'a> {
    fn is_string(&self) -> bool {
        matches!(self.ty.underlying().x, Expr::Ident(n) if n.name == "string")
    }

    fn slice_element(&self, site: &Ty<'_>, name: &str) -> Result<Ty<'a>, Diagnostic> {
        let u = self.ty.underlying();
        if let Expr::ArrayType { len: None, elt, .. } = u.x {
            return Ok(u.at(elt));
        }
        let have = if self.untyped == Some("nil") {
            "untyped nil".into()
        } else {
            self.operand(site)
        };
        Err((
            self.x.pos(),
            format!("invalid {name}: argument must be a slice; have {have}"),
        ))
    }

    fn operand(&self, site: &Ty<'_>) -> String {
        if self.untyped == Some("nil") {
            return "nil".into();
        }
        let s = assign::source(site, self.x);
        if let Some((text, _)) = site.e.argument_constant(site.pkg, site.file, self.x, None) {
            return assign::constant(&s, &text, self.untyped, &self.ty);
        }
        format!("{s} ({})", self.description())
    }
}
