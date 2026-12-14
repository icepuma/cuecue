//! go/types checks indices, make sizes and unsafe lengths against target int.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Ty};
use crate::getgo::render::Bound;

impl Context<'_> {
    pub(in super::super) fn make_size(&mut self, size: &Expr, length: Option<&Expr>) {
        if let Some(cap) = self.index_value(size, None)
            && let Some(length) = length
            && !self.has_invalid_operand(length)
            && let Ok(Some(len)) = self.bound_constant(Bound::Index, length)
            && len > cap
        {
            self.error(
                length.pos(),
                "invalid argument: length and capacity swapped",
            );
        }
    }

    pub(super) fn index_value(&mut self, size: &Expr, limit: Option<u64>) -> Option<u64> {
        self.index_value_in(size, limit, None)
    }

    pub(super) fn index_value_in(
        &mut self,
        size: &Expr,
        limit: Option<u64>,
        literal: Option<&Expr>,
    ) -> Option<u64> {
        if self.has_invalid_operand(size) {
            return None;
        }
        match self.bound_constant(Bound::Index, size) {
            Err(msg) => self.errors.push(msg),
            Ok(Some(n)) => {
                if let Some(max) = limit
                    && n >= max
                {
                    self.error(
                        size.pos(),
                        format!("invalid argument: index {n} out of bounds [0:{max}]"),
                    );
                } else {
                    return Some(n);
                }
            }
            Ok(None) => self.check_size_type(size, literal),
        }
        None
    }

    fn check_size_type(&mut self, size: &Expr, literal: Option<&Expr>) {
        let mut seen = BTreeSet::from_iter(literal.map(std::ptr::from_ref));
        let mut arg = match self.single_operand_in(size, "value", &mut seen) {
            Ok(Some(arg)) => arg,
            Ok(None) => return,
            Err(msg) => return self.errors.push(msg),
        };
        if let Err((pos, msg)) = arg.instantiate_without_target(self.file) {
            return self.error(pos, msg);
        }
        match self.ty(size).runtime_bound(&arg, "index") {
            Err((pos, msg)) => return self.error(pos, msg),
            Ok(errors) => self.report(errors),
        }
        if literal.is_some() {
            self.error(
                size.pos(),
                format!(
                    "index {} must be integer constant",
                    self.file.expression(size)
                ),
            );
        }
    }
}

impl Ty<'_> {
    pub(super) fn unsafe_length(
        &self,
        arg: &Actual<'_>,
        allow_negative: bool,
    ) -> Result<Vec<Diagnostic>, Diagnostic> {
        if let Some(result) =
            self.e
                .length_constant(self.pkg, self.iota, self.file, arg.x, allow_negative)
        {
            return result.map(|_| Vec::new()).map_err(|msg| (arg.x.pos(), msg));
        }
        self.runtime_bound(arg, "length")
    }

    fn runtime_bound(&self, arg: &Actual<'_>, what: &str) -> Result<Vec<Diagnostic>, Diagnostic> {
        // A non-constant shift can still have an untyped left operand.
        // Go gives that operand type int in both length and index contexts.
        if arg.untyped.is_some() {
            let int = self.at(super::values::basic("int").expect("predeclared int"));
            if let Some(err) = arg.implicit_error(self, "int") {
                return Err(err);
            }
            return Ok(self.update_expr_type(arg.x, &int));
        }
        if arg
            .ty
            .underlying_types()
            .all(|u| matches!(u.x, Expr::Ident(n) if super::binary::integer(&n.name)))
        {
            return Ok(Vec::new());
        }
        let source = arg.source(self);
        Err((
            arg.x.pos(),
            format!(
                "invalid argument: {what} {source} ({}) must be integer",
                arg.description()
            ),
        ))
    }
}
