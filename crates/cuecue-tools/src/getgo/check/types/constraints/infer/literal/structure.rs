//! Struct literals use field names or declaration order. Go 1.27 also
//! accepts promoted fields if no pointer indirection is needed.
use super::super::{FieldList, Selection, methods, selector, token};
use super::{Context, Expr, Literal, Ty};
use crate::getgo::{check::field_names, exported};

const MIXED: &str = "mixture of field:value and value elements in struct literal";

impl Context<'_> {
    pub(super) fn struct_elements(
        &mut self,
        literal: &mut Literal<'_, '_>,
        ty: &Ty<'_>,
        fields: &FieldList,
        elts: &[Expr],
        end: token::Pos,
    ) {
        if matches!(elts.first(), Some(Expr::KeyValue { .. })) {
            self.keyed_fields(literal, ty, elts);
            return;
        }
        let base = ty.underlying();
        let other_pkg = base.pkg.import_path != self.pkg.import_path;
        let mut positional = field_names(fields, false);
        for (i, entry) in elts.iter().enumerate() {
            let field = positional.next();
            if matches!(entry, Expr::KeyValue { .. }) {
                self.error(entry.pos(), MIXED);
                literal.unused.insert(std::ptr::from_ref(entry));
                continue;
            }
            let valid = literal.check(self, entry);
            let Some((id, typ)) = field else {
                self.error(
                    entry.pos(),
                    format!("too many values in struct literal of type {}", ty.text()),
                );
                literal
                    .unused
                    .extend(elts[i + 1..].iter().map(std::ptr::from_ref));
                return;
            };
            if other_pkg && !exported(&id.name) {
                self.error(
                    entry.pos(),
                    format!(
                        "implicit assignment to unexported field {} in struct literal of type {}",
                        id.name,
                        ty.text()
                    ),
                );
            } else if valid {
                self.assign_element(literal.root, &base.at(typ), entry, "struct literal");
            }
        }
        if positional.next().is_some() {
            let hint = if other_pkg && field_names(fields, false).any(|(id, _)| !exported(&id.name))
            {
                " (type has unexported fields - use key:value pairs)"
            } else {
                ""
            };
            self.error(
                end,
                format!(
                    "too few values in struct literal of type {}{hint}",
                    ty.text()
                ),
            );
        }
    }

    fn keyed_fields(&mut self, literal: &mut Literal<'_, '_>, ty: &Ty<'_>, elts: &[Expr]) {
        let base = ty.underlying();
        let mut visited = std::collections::BTreeMap::<Vec<usize>, &str>::new();
        for entry in elts {
            let Expr::KeyValue { key, value, .. } = entry else {
                self.error(entry.pos(), MIXED);
                literal.unused.insert(std::ptr::from_ref(entry));
                continue;
            };
            let valid = literal.check(self, value);
            let Expr::Ident(id) = key.as_ref() else {
                self.error(
                    key.pos(),
                    format!(
                        "invalid field name {} in struct literal",
                        self.file.operand_text(key)
                    ),
                );
                continue;
            };
            let name = id.name.as_str();
            let selected = methods::select(&base, false, |n, pkg| {
                n != "_" && n == name && (exported(n) || self.pkg.import_path == pkg)
            });
            let (field, target, indirect) = match selected {
                Some(Selection::Field(field, t, indirect)) => (field, t, indirect),
                Some(Selection::Method(_)) => {
                    self.error(key.pos(), format!("{name} is not a field"));
                    continue;
                }
                _ => {
                    self.error(
                        key.pos(),
                        selector::lookup_error(
                            &base,
                            false,
                            name,
                            &self.pkg.import_path,
                            &ty.text(),
                            true,
                        ),
                    );
                    continue;
                }
            };
            if field.ids.len() > 1 && self.file.go_minor(self.pkg).is_some_and(|v| v < 27) {
                let path = field
                    .ids
                    .iter()
                    .map(|id| id.name.as_str())
                    .collect::<Vec<_>>()
                    .join(".");
                self.error(key.pos(), format!("use of promoted field {path} in struct literal of type {} requires go1.27 or later", ty.text()));
                continue;
            }
            if indirect {
                self.error(
                    key.pos(),
                    format!("invalid implicit pointer indirection to reach {name}"),
                );
                continue;
            }
            if valid {
                self.assign_element(literal.root, &target, value, "struct literal");
            }
            // Field positions order siblings by declaration, like the
            // field indices in go/types.trie. An enclosing field conflicts
            // with the first declared descendant, regardless of use order.
            let path: Vec<_> = field.ids.iter().map(|id| id.pos()).collect();
            let conflict = (1..=path.len())
                .find_map(|i| visited.get_key_value(&path[..i]))
                .or_else(|| {
                    visited
                        .range(path.clone()..)
                        .next()
                        .filter(|(p, _)| p.starts_with(&path))
                });
            if let Some((old, &alt)) = conflict {
                let msg = if name == alt {
                    format!("duplicate field name {name} in struct literal")
                } else if old.len() < path.len() {
                    format!(
                        "cannot specify promoted field {name} and enclosing embedded field {alt}"
                    )
                } else {
                    format!(
                        "cannot specify embedded field {name} and enclosed promoted field {alt}"
                    )
                };
                self.error(key.pos(), msg);
            } else {
                visited.insert(path, name);
            }
        }
    }
}
