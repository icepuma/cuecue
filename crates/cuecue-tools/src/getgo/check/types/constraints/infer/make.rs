//! go/types checks each make size against int, even for 64-bit arguments.
use super::{BTreeSet, Context, Expr};

impl Context<'_> {
    pub(in super::super) fn make_sizes(&mut self, sizes: &[Expr]) {
        let mut length = None;
        for size in sizes {
            if self.has_invalid_operand(size) {
                continue;
            }
            match self.e.index_constant(self.pkg, self.iota, self.file, size) {
                Err(msg) => self.errors.push(msg),
                Ok(Some(n)) => {
                    if length.is_some_and(|len| len > n) {
                        self.error(
                            sizes[0].pos(),
                            "invalid argument: length and capacity swapped",
                        );
                    }
                    length = Some(n);
                }
                Ok(None) => self.check_size_type(size),
            }
        }
    }

    fn check_size_type(&mut self, size: &Expr) {
        let Some(arg) = self.ty(size).single(&mut BTreeSet::new()) else {
            return;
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
