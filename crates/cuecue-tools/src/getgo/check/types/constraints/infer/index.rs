//! go/types/index.go. Resolve the container before checking its indices.
//! A bad index still leaves the result type available for assignment.
use super::super::Inputs;
use super::{Actual, Context, Diagnostic, Expr, Mode, Ty, application, assign, values};

impl<'a> Ty<'a> {
    // Return the result and the underlying container used for bounds or key checks.
    pub(super) fn subscript_type(
        &self,
        base: &Actual<'a>,
    ) -> Result<(Actual<'a>, Self), Diagnostic> {
        self.check_subscript(base, &mut Vec::new())
    }

    fn check_subscript(
        &self,
        base: &Actual<'a>,
        errors: &mut Vec<Diagnostic>,
    ) -> Result<(Actual<'a>, Self), Diagnostic> {
        if matches!(self.x, Expr::Slice { .. }) {
            let u = self.slice_underlying(base, errors)?;
            return self.subscript_term(base, u);
        }
        // Indexing permits different container types when all element
        // types agree. Maps also require identical keys and cannot mix
        // with any non-map. The least addressable term determines mode.
        let mut terms = base.ty.underlying_types();
        let first = terms.next().expect("at least one underlying type");
        let (mut value, mut container) = self.subscript_term(base, first)?;
        let key = |t: &Self| match t.x {
            Expr::MapType { key, .. } => Some(t.at(key).key()),
            _ => None,
        };
        let length = |t: &Self| match t.x {
            Expr::ArrayType { len: Some(n), .. } => t.array_bound(n),
            _ => None,
        };
        for u in terms {
            let (next, other) = self.subscript_term(base, u)?;
            if value.ty.key() != next.ty.key() || key(&container) != key(&other) {
                return Err((base.x.pos(), format!("cannot index {}", base.operand(self))));
            }
            if next.mode == Mode::Value {
                value.mode = Mode::Value;
            }
            // Go starts with the first term's length (-1 if unknown)
            // and only replaces it with a smaller, known array length.
            if let (Some(a), Some(b)) = (length(&container), length(&other))
                && b < a
            {
                container = other;
            }
        }
        Ok((value, container))
    }

    fn byte(&self) -> Self {
        self.rebind(
            self.pkg,
            self.file,
            values::basic("byte").expect("predeclared byte"),
        )
    }

    // Slicing requires a common underlying type. Strings compare as
    // []byte, but any string term rules out a three-index slice.
    fn slice_underlying(
        &self,
        base: &Actual<'a>,
        errors: &mut Vec<Diagnostic>,
    ) -> Result<Self, Diagnostic> {
        let Some(bound) = base.ty.bound() else {
            return Ok(base.ty.underlying());
        };
        let error = |why: String| {
            (
                base.x.pos(),
                format!("cannot slice {}: {why}", base.operand(self)),
            )
        };
        let mut terms = bound.set().terms.into_iter().flatten().map(|t| t.ty);
        let Some(first) = terms.next() else {
            return Err(error(format!("no specific type in {}", base.ty.text())));
        };
        let mut string = None;
        let mut normalize = |u: Self| {
            if matches!(u.x, Expr::Ident(n) if n.name == "string") {
                string = Some(u);
                self.byte().slice()
            } else {
                u
            }
        };
        let common = normalize(first.underlying());
        for t in terms {
            if common.key() != normalize(t.underlying()).key() {
                let err = error(format!(
                    "{} and {} have different underlying types",
                    first.text(),
                    t.text()
                ));
                // After a string term Go still checks the slice bounds.
                let Some(u) = string else { return Err(err) };
                errors.push(err);
                return Ok(u);
            }
        }
        Ok(string.unwrap_or(common))
    }

    fn subscript_term(
        &self,
        base: &Actual<'a>,
        mut u: Self,
    ) -> Result<(Actual<'a>, Self), Diagnostic> {
        let slice = matches!(self.x, Expr::Slice { .. });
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
                let ty = if slice { base.ty.clone() } else { self.byte() };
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
    fn map_index(
        &self,
        site: &Ty<'_>,
        index: &Expr,
        key: &Ty<'_>,
    ) -> Result<Vec<super::Diagnostic>, String> {
        let Some(arg) = self.standalone_operand(index, "value")? else {
            return Ok(Vec::new());
        };
        assign::check_value(site, &arg, key, || "map index".into())
            .map_err(|(pos, msg)| self.diagnostic(pos, msg))
    }

    fn index_operand(&mut self, index: &Expr) -> bool {
        let ty = self.ty(index);
        if ty.is_type_operand() {
            self.error(
                index.pos(),
                format!(
                    "{} (type) is not an expression",
                    self.file.operand_text(index)
                ),
            );
        } else if matches!(index.unparen(), Expr::Ident(n) if n.name == "_") {
            self.error(index.unparen().pos(), "cannot use _ as value or type");
        } else if ty
            .binding(super::super::super::import_base(index))
            .is_none()
            && (self.pkg.builtin(index).is_some() || self.file.unsafe_builtin(index).is_some())
        {
            self.error(
                index.pos(),
                format!(
                    "{} (built-in) must be called",
                    self.file.operand_text(index)
                ),
            );
        } else {
            return true;
        }
        false
    }

    pub(in super::super) fn subscript(&mut self, expr: &Expr, inputs: &mut Inputs<'_, '_>) -> bool {
        let (x, indices, usage, slice) = if let Expr::Slice {
            x, low, high, max, ..
        } = expr
        {
            let bounds = [low, high, max].map(|b| b.as_deref());
            (x.as_ref(), &[][..], "value", Some(bounds))
        } else {
            let (x, indices) = application(expr);
            (x, indices, "value or type", None)
        };
        let index = indices.first();
        let site = self.ty(expr);
        let base = match self.standalone_operand(x, usage) {
            Ok(Some(base)) => base,
            failed => {
                if let Err(msg) = failed {
                    self.errors.push(msg);
                }
                // Go's check.use visits the bounds of an invalid operand,
                // but there is no container to check their ranges against.
                for bound in slice.into_iter().flatten().flatten().chain(indices) {
                    inputs.check(self, bound);
                }
                return false;
            }
        };
        if base.ty.invalid_underlying() {
            return false;
        }
        let mut errors = Vec::new();
        let container = match site.check_subscript(&base, &mut errors) {
            Ok((_, u)) => u,
            Err((pos, msg)) => {
                self.report(errors);
                self.error(pos, msg);
                // A valid but unsliceable operand ends the slice check
                // before Go evaluates the bounds.
                for index in indices {
                    inputs.check(self, index);
                }
                if let Some(bounds) = slice {
                    for bound in bounds.into_iter().flatten() {
                        inputs.unused.insert(std::ptr::from_ref(bound));
                    }
                }
                return false;
            }
        };
        let mut key_check = None;
        let length = match container.x {
            Expr::ArrayType { len: Some(n), .. } => container.array_bound(n),
            Expr::Ident(_) => self.e.string_length(&site, x),
            Expr::MapType { key, .. } => {
                key_check = index.map(|index| self.map_index(&site, index, &container.at(key)));
                None
            }
            _ => None,
        };
        self.report(errors);
        if let Some(extra) = indices.get(1) {
            self.error(extra.pos(), "invalid operation: more than one index");
        }
        // The result type remains usable after a failed index check.
        if index.is_some_and(|i| !inputs.check(self, i) || !self.index_operand(i)) {
            return true;
        }
        if let Some(check) = key_check {
            match check {
                Ok(errors) => self.report(errors),
                Err(msg) => self.errors.push(msg),
            }
            return true;
        }
        if let Some(bounds) = slice {
            let limit = length.and_then(|n| n.checked_add(1));
            let values = bounds.map(|bound| {
                let i = bound?;
                if !inputs.check(self, i) {
                    return None;
                }
                self.index_value(i, limit)
            });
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
        } else if let Some(index) = index {
            self.index_value(index, length);
        }
        true
    }
}
