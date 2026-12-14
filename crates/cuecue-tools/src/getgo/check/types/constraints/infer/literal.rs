//! Composite literal checks follow go/types.compositeLit and indexedElts.
mod structure;
use super::super::Inputs;
use super::{BTreeSet, Context, Expr, Ty, assign};
use crate::getgo::render::Bound;

impl<'ctx> Context<'ctx> {
    pub(in super::super) fn array_length(&mut self, length: &Expr) {
        if self.has_invalid_operand(length) {
            return;
        }
        match self.bound_constant(Bound::Array, length) {
            Ok(Some(_)) => {}
            Err(err) => {
                self.errors.extend(err.diagnostic);
                if err.unknown
                    && let Ok(Some(arg)) = self.single_operand(length, "value")
                {
                    let source = self.file.operand_text(length);
                    let desc = assign::constant(&source, "unknown", arg.untyped, &arg.ty);
                    let message = if arg.ty.all_integer() {
                        format!("invalid array length {desc}")
                    } else {
                        format!("array length {desc} must be integer")
                    };
                    self.error(length.pos(), message);
                }
            }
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

    pub(in super::super) fn literal_elements(
        &mut self,
        literal: &mut Inputs<'_, '_>,
        ty: &Ty<'_>,
        expr: &Expr,
    ) {
        let Expr::CompositeLit { elts, rbrace, .. } = expr else {
            unreachable!()
        };
        let base = ty.underlying();
        match base.x {
            Expr::ArrayType { len, elt, .. } => {
                let limit = len.as_ref().and_then(|n| base.array_bound(n));
                self.indexed_elements(literal, &base.at(elt), limit, elts);
            }
            Expr::MapType { key, value, .. } => {
                self.map_elements(literal, &base.at(key), &base.at(value), elts);
            }
            Expr::StructType { fields, .. } if !elts.is_empty() => {
                self.struct_elements(literal, ty, fields, elts, *rbrace);
            }
            _ => {}
        }
    }

    fn indexed_elements(
        &mut self,
        literal: &mut Inputs<'_, '_>,
        element: &Ty<'_>,
        limit: Option<u64>,
        elts: &[Expr],
    ) {
        let mut visited = BTreeSet::new();
        let mut index = 0;
        for entry in elts {
            let (value, valid) = if let Expr::KeyValue { key, value, .. } = entry {
                let explicit = if literal.check(self, key) {
                    self.index_value_in(key, limit, Some(literal.root))
                } else {
                    None
                };
                if let Some(n) = explicit {
                    index = n;
                } else {
                    literal.invalid.insert(std::ptr::from_ref(entry));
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
            self.element(literal, element, value, "array or slice literal");
        }
    }

    fn map_elements(
        &mut self,
        literal: &mut Inputs<'_, '_>,
        key_type: &Ty<'_>,
        value_type: &Ty<'_>,
        elts: &[Expr],
    ) {
        let mut visited = BTreeSet::new();
        let interface = key_type.underlying().interface() && key_type.bound().is_none();
        for entry in elts {
            let Expr::KeyValue { key, value, .. } = entry else {
                literal.unused.insert(std::ptr::from_ref(entry));
                self.error(entry.pos(), "missing key in map literal");
                continue;
            };
            let Some(actual) = self.element(literal, key_type, key, "map literal") else {
                literal.unused.insert(std::ptr::from_ref(value.as_ref()));
                continue;
            };
            // Concrete keys convert to the declared type. Interface keys
            // retain the defaulted dynamic type as part of their identity.
            let target = if interface { &actual } else { key_type };
            if let Expr::Ident(n) = target.underlying().x
                && let Some((id, text)) =
                    self.e.map_key(self.pkg, self.iota, self.file, key, &n.name)
                && !visited.insert((interface.then(|| actual.key()), id))
            {
                literal.unused.insert(std::ptr::from_ref(value.as_ref()));
                self.error(key.pos(), format!("duplicate key {text} in map literal"));
                continue;
            }
            self.element(literal, value_type, value, "map literal");
        }
    }

    fn element<'a>(
        &mut self,
        literal: &mut Inputs<'_, '_>,
        want: &Ty<'a>,
        value: &'a Expr,
        context: &str,
    ) -> Option<Ty<'a>>
    where
        'ctx: 'a,
    {
        if let Expr::CompositeLit { typ: None, .. } = value {
            let u = want.underlying();
            let nested = if let Expr::Star { x, .. } = u.x {
                u.at(x)
            } else {
                want.clone()
            };
            if !matches!(
                nested.underlying().x,
                Expr::ArrayType { .. } | Expr::MapType { .. } | Expr::StructType { .. }
            ) {
                literal.check(self, value);
                self.error(
                    value.pos(),
                    format!("invalid composite literal element type {}", want.text()),
                );
                return None;
            }
            self.literal_elements(literal, &nested, value);
            return Some(want.clone());
        }
        if !literal.check(self, value) {
            return None;
        }
        self.assign_element(literal.root, want, value, context)
    }

    fn assign_element<'a>(
        &mut self,
        root: &Expr,
        want: &Ty<'a>,
        value: &'a Expr,
        context: &str,
    ) -> Option<Ty<'a>>
    where
        'ctx: 'a,
    {
        // The type of a variable inferred from this literal is still unresolved.
        let mut seen = BTreeSet::from([std::ptr::from_ref(root)]);
        let arg = match self.single_operand_in(value, "value", &mut seen) {
            Ok(arg) => arg?,
            Err(msg) => {
                self.errors.push(msg);
                return None;
            }
        };
        match assign::check_value(&self.ty(value), &arg, want, || context.into()) {
            Err((pos, msg)) => {
                self.error(pos, msg);
                return None;
            }
            Ok(errors) => self.report(errors),
        }
        Some(arg.ty)
    }
}
