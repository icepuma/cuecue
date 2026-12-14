//! go/types built-ins that preserve untyped constants. Use the same exact
//! constant arithmetic as the schema writer for implicit conversions.
use super::{Actual, Diagnostic, Ty, assign, values};
use crate::getgo::render::numeric;

// Updates to an operand's final type can report errors while leaving the
// builtin result usable. Only Err suppresses checks of the enclosing expression.
type NumericResult = Result<Vec<Diagnostic>, Vec<Diagnostic>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ordered {
    String,
    Number,
    Mixed,
}

impl Ty<'_> {
    // Apply the component conversion to every term and retain its tilde.
    pub(super) fn component_type(&self, name: &str, pos: super::token::Pos) -> Option<Self> {
        let map = |t: &Self| {
            let result = match (name, t.underlying().key().as_str()) {
                ("complex", "float32") => "complex64",
                ("complex", "float64") => "complex128",
                ("real" | "imag", "complex64") => "float32",
                ("real" | "imag", "complex128") => "float64",
                _ => return None,
            };
            Some(t.at(values::basic(result)?))
        };
        let Some(bound) = self.bound() else {
            return map(self);
        };
        let mut terms = bound.set().terms?;
        for term in &mut terms {
            term.ty = map(&term.ty)?;
        }
        Some(Self {
            derived: Some(super::Rc::new(super::super::Derived { pos, terms })),
            ..self.clone()
        })
    }

    fn generic_component_error(&self, name: &str, arg: &Actual<'_>) -> Diagnostic {
        let operand = arg.operand(self);
        (
            arg.x.pos(),
            format!(
                "{operand} not supported as argument to built-in {name} for go1.18 (see go.dev/issue/50937)"
            ),
        )
    }

    // All terms must be ordered. A union of numbers and strings is
    // ordered but cannot accept an untyped number or string.
    fn ordered(&self) -> Option<Ordered> {
        let mut class = None;
        for term in self.underlying_types() {
            let kind = match term.text().as_str() {
                "string" => Ordered::String,
                n if numeric(n) => Ordered::Number,
                _ => return None,
            };
            class = Some(if class.is_some_and(|k| k != kind) {
                Ordered::Mixed
            } else {
                kind
            });
        }
        class
    }
}

impl Actual<'_> {
    pub(super) fn type_name(&self) -> String {
        self.untyped
            .map_or_else(|| self.ty.text(), |k| format!("untyped {k}"))
    }

    pub(super) fn conversion_error(&self, site: &Ty<'_>, target: &Ty<'_>) -> Option<Diagnostic> {
        let kind = self.untyped?;
        if target.bound().is_none() {
            return self.implicit_error(site, &target.underlying().text());
        }
        for u in target.underlying_types() {
            let invalid = if kind == "nil" {
                !assign::nilable(&u)
            } else {
                self.implicit_error(site, &u.text()).is_some()
            };
            if invalid {
                return Some((
                    self.x.pos(),
                    format!(
                        "cannot convert {} to type {}",
                        self.operand(site),
                        target.text()
                    ),
                ));
            }
        }
        None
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
                Ok(self.update_expr_type(x.x, &target))
            }
            _ if x.ty.component_type(name, self.x.pos()).is_some() => {
                Ok(if x.ty.bound().is_some() {
                    vec![self.generic_component_error(name, x)]
                } else {
                    Vec::new()
                })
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
        let mut errors = Vec::new();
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
                    let mut valid = true;
                    for arg in [x, y] {
                        if let Some(err) = arg.implicit_error(self, "float64") {
                            valid = false;
                            errors.push(err);
                        } else {
                            errors.extend(self.update_expr_type(arg.x, &float));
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
                    if let Some(err) = val.conversion_error(self, &typed.ty) {
                        return Err(vec![err]);
                    }
                    errors.extend(self.update_expr_type(val.x, &typed.ty));
                    *text = typed.ty.text();
                }
                u.key()
            }
        };
        let pos = x.x.pos();
        if a != b || (x.untyped.is_none() && y.untyped.is_none() && x.ty.key() != y.ty.key()) {
            return Err(vec![(
                pos,
                format!(
                    "invalid operation: {} (mismatched types {a} and {b})",
                    self.call_text()
                ),
            )]);
        }
        let target = if x.untyped.is_some() { &y.ty } else { &x.ty };
        if target.bound().is_some() && target.component_type("complex", self.x.pos()).is_some() {
            let first = Actual {
                ty: target.clone(),
                untyped: None,
                ..x.clone()
            };
            errors.push(self.generic_component_error("complex", &first));
            return Ok(errors);
        }
        if !matches!(base.as_str(), "float32" | "float64" | "untyped float") {
            return Err(vec![(
                pos,
                format!("invalid argument: arguments have type {a}, expected floating-point"),
            )]);
        }
        Ok(errors)
    }

    fn extrema(&self, name: &str, args: &[Actual<'_>]) -> NumericResult {
        let mut current = &args[0];
        let mut winner = 0;
        let mut converted = 0;
        for (i, arg) in args.iter().enumerate() {
            let Some(class) = arg.ty.ordered() else {
                let desc = arg.operand(self);
                return Err(vec![(
                    arg.x.pos(),
                    format!("invalid argument: {desc} cannot be ordered"),
                )]);
            };
            if i == 0 {
                continue;
            }
            if Some(class) != current.ty.ordered()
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
                if let Some(err) = arg.conversion_error(self, &current.ty) {
                    return Err(vec![err]);
                }
            } else if arg.untyped.is_none() {
                let selected = Actual {
                    untyped: current.untyped,
                    ..args[winner].clone()
                };
                if let Some(err) = selected.conversion_error(self, &arg.ty) {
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
            .filter_map(|(_, a)| a.conversion_error(self, &current.ty))
            .chain(
                args.iter()
                    .filter(|arg| arg.untyped.is_some())
                    .flat_map(|arg| self.update_expr_type(arg.x, &current.ty)),
            )
            .collect())
    }
}
