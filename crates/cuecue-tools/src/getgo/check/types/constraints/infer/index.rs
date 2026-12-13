//! go/types/index.go. Resolve the container before checking its indices.
//! A bad index still leaves the result type available for assignment.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Mode, Ty, application, assign, values};

impl<'a> Ty<'a> {
    // Return the result and the underlying container used for bounds or key checks.
    pub(super) fn subscript_type(
        &self,
        base: &Actual<'a>,
    ) -> Result<(Actual<'a>, Self), Diagnostic> {
        let slice = matches!(self.x, Expr::Slice { .. });
        let mut u = base.ty.underlying();
        let pointer = matches!(u.x, Expr::Star { .. });
        if let Expr::Star { x, .. } = u.x {
            u = u.at(x).underlying();
        }
        let (ty, mode) = match u.x {
            Expr::ArrayType { len, elt, .. } if !pointer || len.is_some() => {
                let variable = pointer || len.is_none() || base.mode == Mode::Variable;
                if !slice {
                    (
                        u.at(elt),
                        if variable {
                            Mode::Variable
                        } else {
                            Mode::Value
                        },
                    )
                } else if !variable {
                    return Err((
                        base.x.pos(),
                        format!("cannot slice unaddressable value {}", base.operand(self)),
                    ));
                } else if len.is_none() {
                    (base.ty.clone(), Mode::Value)
                } else {
                    (u.at(elt).slice(), Mode::Value)
                }
            }
            Expr::MapType { value, .. } if !slice && !pointer => (u.at(value), Mode::MapIndex),
            Expr::Ident(n) if !pointer && n.name == "string" => {
                if let Expr::Slice { max: Some(max), .. } = self.x {
                    return Err((
                        max.pos(),
                        "invalid operation: 3-index slice of string".into(),
                    ));
                }
                let ty = if slice {
                    base.ty.clone()
                } else {
                    self.at(values::basic("byte").expect("predeclared byte"))
                };
                (ty, Mode::Value)
            }
            _ => {
                let op = if slice { "slice" } else { "index" };
                return Err((base.x.pos(), format!("cannot {op} {}", base.operand(self))));
            }
        };
        Ok((
            Actual {
                x: self.x,
                ty,
                mode,
                untyped: None,
            },
            u,
        ))
    }
}

impl Context<'_> {
    pub(super) fn index_operand<'a>(
        &'a self,
        x: &'a Expr,
        usage: &str,
    ) -> Result<Option<Actual<'a>>, String> {
        if self.has_invalid_operand(x) {
            return Ok(None);
        }
        let site = self.ty(x);
        let Some(mut vals) = site.values(&mut BTreeSet::new()) else {
            return Ok(None);
        };
        if let [arg] = vals.as_mut_slice() {
            arg.x = x;
            return Ok(vals.pop());
        }
        let msg = if vals.is_empty() {
            format!("{} (no value) used as {usage}", self.file.operand_text(x))
        } else {
            site.multiple_values(x, &vals)
        };
        Err(self.diagnostic(x.pos(), msg))
    }

    fn checked_operand<'a>(
        &'a self,
        x: &'a Expr,
        usage: &str,
    ) -> Result<Option<Actual<'a>>, String> {
        let arg = self.index_operand(x, usage)?;
        if arg.is_some()
            && matches!(
                x.unparen(),
                Expr::Binary { .. } | Expr::Unary { .. } | Expr::BasicLit(_)
            )
        {
            self.e
                .is_constant(self.pkg, self.iota, self.inherited, self.file, x)?;
        }
        Ok(arg)
    }

    fn map_index(&self, site: &Ty<'_>, index: &Expr, key: &Ty<'_>) -> Result<(), String> {
        if let Some(arg) = self.checked_operand(index, "value")? {
            assign::check_value(site, &arg, key, || "map index".into())
                .map_err(|(pos, msg)| self.diagnostic(pos, msg))?;
        }
        Ok(())
    }

    pub(in super::super) fn subscript(&mut self, expr: &Expr) -> bool {
        let (x, indices, usage) = if let Expr::Slice { x, .. } = expr {
            (x.as_ref(), &[][..], "value")
        } else {
            let (x, indices) = application(expr);
            (x, indices, "value or type")
        };
        let site = self.ty(expr);
        let base = match self.checked_operand(x, usage) {
            Ok(Some(base)) => base,
            Ok(None) => return false,
            Err(msg) => {
                self.errors.push(msg);
                return false;
            }
        };
        let container = match site.subscript_type(&base) {
            Ok((_, u)) => u,
            Err((pos, msg)) => {
                self.error(pos, msg);
                return false;
            }
        };
        let mut key_check = None;
        let length = match container.x {
            Expr::ArrayType { len: Some(n), .. } => container.array_bound(n),
            Expr::Ident(_) => self.e.string_length(self.pkg, self.iota, self.file, x),
            Expr::MapType { key, .. } => {
                key_check = indices
                    .first()
                    .map(|index| self.map_index(&site, index, &container.at(key)));
                None
            }
            _ => None,
        };
        if let Some(extra) = indices.get(1) {
            self.error(extra.pos(), "invalid operation: more than one index");
        }
        if let Some(check) = key_check {
            if let Err(msg) = check {
                self.errors.push(msg);
            }
            return true;
        }
        if let Expr::Slice { low, high, max, .. } = expr {
            let limit = length.and_then(|n| n.checked_add(1));
            let bounds = [low, high, max];
            let values =
                bounds.map(|bound| bound.as_deref().and_then(|i| self.index_value(i, limit)));
            // Go reports only the first reversed pair, even if the
            // middle index is unknown or invalid.
            for (i, j) in [(0, 1), (0, 2), (1, 2)] {
                if let (Some(a), Some(b), Some(at)) = (values[i], values[j], bounds[j])
                    && b < a
                {
                    self.error(at.pos(), format!("invalid slice indices: {b} < {a}"));
                    break;
                }
            }
        } else if let Some(index) = indices.first() {
            self.index_value(index, length);
        }
        true
    }
}
