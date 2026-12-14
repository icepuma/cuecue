//! go/types built-ins that preserve untyped constants. Use the same exact
//! constant arithmetic as the schema writer for implicit conversions.
use super::{Actual, Diagnostic, Ty, assign, values};
use crate::getgo::render::numeric;

// Updates to an operand's final type can report errors while leaving the
// builtin result usable. Only Err suppresses checks of the enclosing expression.
type NumericResult = Result<Vec<Diagnostic>, Vec<Diagnostic>>;

impl Actual<'_> {
    pub(super) fn type_name(&self) -> String {
        self.untyped
            .map_or_else(|| self.ty.text(), |k| format!("untyped {k}"))
    }

    pub(super) fn implicit_error(&self, site: &Ty<'_>, target: &str) -> Option<Diagnostic> {
        let kind = self.untyped?;
        if kind == target && matches!(kind, "string" | "bool") {
            return None;
        }
        let pos = self.x.pos();
        if values::rank(kind).is_some()
            && (numeric(target) || matches!(target, "complex64" | "complex128"))
        {
            let (text, reason) =
                site.e
                    .argument_constant(site.pkg, site.iota, site.file, self.x, Some(target))?;
            reason?;
            let reason = if matches!(kind, "float" | "complex")
                && numeric(target)
                && !matches!(target, "float32" | "float64")
            {
                "truncated to"
            } else {
                "overflows"
            };
            let desc = assign::constant(&site.file.expression(self.x), &text, Some(kind), &self.ty);
            return Some((pos, format!("{desc} {reason} {target}")));
        }
        Some((
            pos,
            format!("cannot convert {} to type {target}", self.operand(site)),
        ))
    }
}

impl Ty<'_> {
    pub(super) fn numeric_call(&self, name: &str, args: &[Actual<'_>]) -> NumericResult {
        let x = &args[0];
        match name {
            "min" | "max" => self.extrema(name, args),
            "complex" => self.complex(x, &args[1]),
            _ if x.untyped == Some("nil") => Err(vec![(
                x.x.pos(),
                "cannot convert nil to type complex128".into(),
            )]),
            _ if x.untyped.and_then(values::rank).is_some() => {
                let target = self.at(values::basic("complex128").expect("predeclared complex128"));
                Ok(self.shift_context(x.x, &target).into_iter().collect())
            }
            _ if matches!(x.ty.underlying().key().as_str(), "complex64" | "complex128") => {
                Ok(Vec::new())
            }
            _ => Err(vec![(
                x.x.pos(),
                format!(
                    "invalid argument: argument has type {}, expected complex type",
                    x.type_name()
                ),
            )]),
        }
    }

    fn complex(&self, x: &Actual<'_>, y: &Actual<'_>) -> NumericResult {
        let mut shift = None;
        let mut a = x.type_name();
        let mut b = y.type_name();
        let base = match (x.untyped, y.untyped) {
            (Some(k), Some(l)) => {
                // A variable shift count makes an untyped operand nonconstant.
                // Go converts both operands to float64 in this case.
                if k == "nil"
                    || l == "nil"
                    || [x, y].iter().any(|arg| {
                        matches!(
                            self.e
                                .is_constant(self.pkg, self.iota, None, self.file, arg.x),
                            Ok(false)
                        )
                    })
                {
                    let float = self.at(values::basic("float64").expect("predeclared float64"));
                    let mut errors = Vec::new();
                    let mut valid = true;
                    for arg in [x, y] {
                        if let Some(err) = arg.implicit_error(self, "float64") {
                            valid = false;
                            errors.push(err);
                        } else if let Some(err) = self.shift_context(arg.x, &float) {
                            errors.push(err);
                        }
                    }
                    return if valid { Ok(errors) } else { Err(errors) };
                }
                for (arg, t) in [(x, &mut a), (y, &mut b)] {
                    if arg.untyped.and_then(values::rank).is_some()
                        && (arg.untyped != Some("complex")
                            || self.e.real_constant(self.pkg, self.iota, self.file, arg.x))
                    {
                        *t = "untyped float".into();
                    }
                }
                a.clone()
            }
            (None, None) => {
                if x.ty.key() == y.ty.key() {
                    b.clone_from(&a);
                }
                x.ty.underlying().key()
            }
            _ => {
                let (val, typed, text) = if x.untyped.is_some() {
                    (x, y, &mut a)
                } else {
                    (y, x, &mut b)
                };
                let u = typed.ty.underlying();
                if val.untyped == Some("nil") && assign::nilable(&u) {
                    // Untyped nil retains its type.
                } else if u.interface() {
                    *text = val.ty.text();
                } else {
                    if let Some(err) = val.implicit_error(self, &u.text()) {
                        return Err(vec![err]);
                    }
                    shift = self.shift_context(val.x, &typed.ty);
                    *text = typed.ty.text();
                }
                u.key()
            }
        };
        let pos = x.x.pos();
        if a != b {
            return Err(vec![(
                pos,
                format!(
                    "invalid operation: {} (mismatched types {a} and {b})",
                    self.call_text()
                ),
            )]);
        }
        if !matches!(base.as_str(), "float32" | "float64" | "untyped float") {
            return Err(vec![(
                pos,
                format!("invalid argument: arguments have type {a}, expected floating-point"),
            )]);
        }
        Ok(shift.into_iter().collect())
    }

    fn extrema(&self, name: &str, args: &[Actual<'_>]) -> NumericResult {
        let mut current = &args[0];
        let mut winner = 0;
        let mut converted = 0;
        for (i, arg) in args.iter().enumerate() {
            let base = arg.ty.underlying().text();
            if base != "string" && !numeric(&base) {
                let desc = arg.operand(self);
                return Err(vec![(
                    arg.x.pos(),
                    format!("invalid argument: {desc} cannot be ordered"),
                )]);
            }
            if i == 0 {
                continue;
            }
            if (base == "string") != (current.ty.underlying().text() == "string")
                || (current.untyped.is_none()
                    && arg.untyped.is_none()
                    && current.ty.key() != arg.ty.key())
            {
                let source = arg.source(self);
                return Err(vec![(
                    arg.x.pos(),
                    format!(
                        "invalid argument: mismatched types {} (previous argument) and {} (type of {source})",
                        current.type_name(),
                        arg.type_name()
                    ),
                )]);
            }
            if current.untyped.is_none() {
                if let Some(err) = arg.implicit_error(self, &current.ty.underlying().text()) {
                    return Err(vec![err]);
                }
            } else if arg.untyped.is_none() {
                let selected = Actual {
                    untyped: current.untyped,
                    ..args[winner].clone()
                };
                if let Some(err) = selected.implicit_error(self, &base) {
                    return Err(vec![err]);
                }
                converted = i;
                current = arg;
            } else {
                if arg.untyped.and_then(values::rank) > current.untyped.and_then(values::rank) {
                    current = arg;
                }
                if self.e.preferred_constant(
                    self.pkg,
                    self.iota,
                    self.file,
                    name,
                    args[winner].x,
                    arg.x,
                ) {
                    winner = i;
                }
            }
        }
        // go/types updates the other untyped arguments only after all
        // comparisons succeed, including operands that did not win.
        Ok(args[..converted]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != winner)
            .filter_map(|(_, a)| a.implicit_error(self, &current.ty.underlying().text()))
            .chain(
                args.iter()
                    .filter(|arg| arg.untyped.is_some())
                    .filter_map(|arg| self.shift_context(arg.x, &current.ty)),
            )
            .collect())
    }
}
