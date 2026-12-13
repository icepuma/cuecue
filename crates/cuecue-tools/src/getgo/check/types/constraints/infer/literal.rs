//! Array and slice literal indices follow go/types.indexedElts.
use super::{BTreeSet, Context, Expr, Ty, assign};
use crate::getgo::render::Bound;

impl Context<'_> {
    pub(in super::super) fn array_length(&mut self, length: &Expr) {
        if self.has_invalid_operand(length) {
            return;
        }
        match self.bound_constant(Bound::Array, length) {
            Ok(Some(_)) => {}
            Err(msg) => self.errors.push(msg),
            Ok(None) => {
                if let Expr::Ident(n) = length {
                    self.error(n.pos(), format!("invalid array length {}", n.name));
                } else if let Ok(Some(arg)) = self.single_operand(length, "value") {
                    let desc = arg.operand(&self.ty(length));
                    self.error(
                        length.pos(),
                        format!("array length {desc} must be constant"),
                    );
                }
            }
        }
    }

    pub(in super::super) fn indexed_elements(
        &mut self,
        literal: &Expr,
        ty: &Ty<'_>,
        elts: &[Expr],
    ) {
        let array = ty.underlying();
        let Expr::ArrayType { len, elt, .. } = array.x else {
            return;
        };
        let limit = len.as_ref().and_then(|n| array.array_bound(n));
        let element = array.at(elt);
        let mut visited = BTreeSet::new();
        // The type of a variable inferred from this literal is still unresolved.
        let mut seen = BTreeSet::from([std::ptr::from_ref(literal)]);
        let mut index = 0;
        for entry in elts {
            let (value, valid) = if let Expr::KeyValue { key, value, .. } = entry {
                let explicit = self.index_value_in(key, limit, Some(literal));
                if let Some(n) = explicit {
                    index = n;
                }
                (value.as_ref(), explicit.is_some())
            } else if let Some(n) = limit
                && index >= n
            {
                self.error(
                    entry.pos(),
                    format!("index {index} is out of bounds (>= {n})"),
                );
                (entry, false)
            } else {
                (entry, true)
            };
            if valid && !visited.insert(index) {
                self.error(
                    entry.pos(),
                    format!("duplicate index {index} in array or slice literal"),
                );
            }
            index += 1;
            if let Expr::CompositeLit {
                typ: None, elts, ..
            } = value
            {
                let mut nested = element.underlying();
                if let Expr::Star { x, .. } = nested.x {
                    nested = nested.at(x);
                }
                self.indexed_elements(literal, &nested, elts);
                continue;
            }
            match self.single_operand_in(value, "value", &mut seen) {
                Ok(Some(arg)) => {
                    if let Err((pos, msg)) =
                        assign::check_value(&self.ty(value), &arg, &element, || {
                            "array or slice literal".into()
                        })
                    {
                        self.error(pos, msg);
                    }
                }
                Err(msg) => self.errors.push(msg),
                Ok(None) => {}
            }
        }
    }
}
