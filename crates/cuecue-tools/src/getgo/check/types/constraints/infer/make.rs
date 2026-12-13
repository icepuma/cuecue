//! go/types checks indices, make sizes and unsafe lengths against target int.
use super::{Actual, Context, Diagnostic, Expr, Ty};

impl Context<'_> {
    pub(in super::super) fn make_sizes(&mut self, sizes: &[Expr]) {
        let mut length = None;
        for size in sizes {
            if let Some(n) = self.index_value(size, None) {
                if length.is_some_and(|len| len > n) {
                    self.error(
                        sizes[0].pos(),
                        "invalid argument: length and capacity swapped",
                    );
                }
                length = Some(n);
            }
        }
    }

    pub(super) fn index_value(&mut self, size: &Expr, limit: Option<u64>) -> Option<u64> {
        if self.has_invalid_operand(size) {
            return None;
        }
        match self
            .e
            .index_constant(self.pkg, self.iota, self.inherited, self.file, size)
        {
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
            Ok(None) => self.check_size_type(size),
        }
        None
    }

    fn check_size_type(&mut self, size: &Expr) {
        let arg = match self.single_operand(size, "value") {
            Ok(Some(arg)) => arg,
            Ok(None) => return,
            Err(msg) => return self.errors.push(msg),
        };
        if let Err((pos, msg)) = self.ty(size).runtime_bound(&arg, "index") {
            self.error(pos, msg);
        }
    }
}

impl Ty<'_> {
    pub(super) fn unsafe_length(
        &self,
        arg: &Actual<'_>,
        allow_negative: bool,
    ) -> Result<(), Diagnostic> {
        if let Some(result) =
            self.e
                .length_constant(self.pkg, self.iota, self.file, arg.x, allow_negative)
        {
            return result.map(|_| ()).map_err(|msg| (arg.x.pos(), msg));
        }
        self.runtime_bound(arg, "length")
    }

    fn runtime_bound(&self, arg: &Actual<'_>, what: &str) -> Result<(), Diagnostic> {
        // A non-constant shift can still have an untyped left operand.
        // Go gives that operand type int in both length and index contexts.
        if arg.untyped.is_some() {
            let int = self.at(super::values::basic("int").expect("predeclared int"));
            if let Some(err) = arg
                .implicit_error(self, "int")
                .or_else(|| self.shift_context(arg.x, &int))
            {
                return Err(err);
            }
            return Ok(());
        }
        if matches!(arg.ty.underlying().x, Expr::Ident(n) if super::binary::integer(&n.name)) {
            return Ok(());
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
