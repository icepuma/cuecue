//! go/types checks each make size against int, even for 64-bit arguments.
use super::{Context, Expr};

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
        let arg = match self.index_operand(size, "value") {
            Ok(Some(arg)) => arg,
            Ok(None) => return,
            Err(msg) => return self.errors.push(msg),
        };
        if matches!(arg.ty.underlying().x, Expr::Ident(n) if crate::getgo::render::numeric(&n.name) && !matches!(n.name.as_str(),"float32"|"float64"))
        {
            return;
        }
        self.error(
            size.pos(),
            format!(
                "invalid argument: index {} ({}) must be integer",
                self.file.expression(size),
                arg.description()
            ),
        );
    }
}
