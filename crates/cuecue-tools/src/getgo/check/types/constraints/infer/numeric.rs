//! go/types built-ins that preserve untyped constants. Use the same exact
//! constant arithmetic as the schema writer for implicit conversions.
use super::{Actual, Diagnostic, Ty, arity, assign, values};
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

// A comparison can change the winning value without changing the type
// (an untyped operand), or the type without changing the value (promotion).
// Once a runtime value enters the call, Go stops selecting constants.
#[derive(Default)]
struct Extremum {
    winner: usize,
    type_index: usize,
    runtime: bool,
}

impl Extremum {
    fn include(&mut self, site: &Ty<'_>, name: &str, args: &[Actual<'_>], i: usize) {
        let prev = &args[self.type_index];
        let arg = &args[i];
        if prev.untyped.is_some()
            && (arg.untyped.is_none()
                || arg.untyped.and_then(values::rank) > prev.untyped.and_then(values::rank))
        {
            self.type_index = i;
        }
        if i == 0 {
            self.runtime = !matches!(site.e.is_constant(site, None, arg.x), Ok(true));
            return;
        }
        if self.runtime {
            return;
        }
        // As in go/types.matchTypes, round before testing for a strict
        // improvement. Ties keep the earlier operand's alias.
        let current = &args[self.type_index];
        let target = current
            .untyped
            .is_none()
            .then(|| current.ty.underlying().key());
        match site
            .e
            .preferred_constant(site, name, args[self.winner].x, arg.x, target.as_deref())
        {
            Some(true) => {
                self.winner = i;
                if arg.untyped.is_none() {
                    self.type_index = i;
                }
            }
            Some(false) => {}
            None => self.runtime = true,
        }
    }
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
            let base = target.underlying();
            // The predeclared error interface has no underlying syntax node.
            if base.interface() && base.key() == "error" {
                return self.implicit_error(site, "interface{Error() string}");
            }
            return self.implicit_error(site, &base.text());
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
            let (text, reason) = site.e.argument_constant(site, self.x, Some(target))?;
            reason?;
            let reason = if matches!(kind, "float" | "complex")
                && numeric(target)
                && !matches!(target, "float32" | "float64")
            {
                "truncated to"
            } else {
                "overflows"
            };
            let desc =
                assign::constant(&site.file.operand_text(self.x), &text, Some(kind), &self.ty);
            return Some((pos, format!("{desc} {reason} {target}")));
        }
        Some((
            pos,
            format!("cannot convert {} to type {target}", self.operand(site)),
        ))
    }
}

impl Ty<'_> {
    // On failure go/types retains the last converted operand. Reuse the
    // checker so an error stops promotion at exactly the same argument.
    pub(super) fn numeric_operand_type(&self, name: &str, args: &[Actual<'_>]) -> Option<String> {
        match (name, args) {
            ("min" | "max", [_, ..]) => {
                let mut selection = Extremum::default();
                let _ = self.extrema(name, args, &mut selection);
                Some(arity::summary(std::slice::from_ref(
                    &args[selection.type_index],
                )))
            }
            ("complex", [x, y]) => {
                let mut converted = None;
                let _ = self.complex(x, y, &mut converted);
                converted
            }
            _ => None,
        }
    }

    pub(super) fn numeric_call(&self, name: &str, args: &[Actual<'_>]) -> NumericResult {
        let x = &args[0];
        match name {
            "min" | "max" => self.extrema(name, args, &mut Extremum::default()),
            "complex" => self.complex(x, &args[1], &mut None),
            _ if x.ty.invalid_type() => Err(Vec::new()),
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

    fn complex_float64(
        &self,
        x: &Actual<'_>,
        y: &Actual<'_>,
        converted: &mut Option<String>,
    ) -> NumericResult {
        let mut errors = Vec::new();
        let float = self.at(values::basic("float64").expect("predeclared float64"));
        let mut valid = true;
        for (i, arg) in [x, y].into_iter().enumerate() {
            if let Some(err) = arg.implicit_error(self, "float64") {
                valid = false;
                errors.push(err);
            } else {
                if i == 0 {
                    *converted = Some(float.text());
                }
                errors.extend(self.update_expr_type(arg.x, &float));
            }
        }
        if valid { Ok(errors) } else { Err(errors) }
    }

    fn complex(
        &self,
        x: &Actual<'_>,
        y: &Actual<'_>,
        converted: &mut Option<String>,
    ) -> NumericResult {
        if x.ty.invalid_type()
            || y.ty.invalid_type()
            || x.untyped.is_some() && y.ty.invalid_underlying()
            || y.untyped.is_some() && x.ty.invalid_underlying()
        {
            return Err(Vec::new());
        }
        let mut errors = Vec::new();
        let mut a = x.type_name();
        let mut b = y.type_name();
        let base = match (x.untyped, y.untyped) {
            (Some(k), Some(l)) => {
                // A variable shift count makes an untyped operand nonconstant.
                // Go converts both operands to float64 in this case.
                if k == "nil"
                    || l == "nil"
                    || [x, y]
                        .iter()
                        .any(|arg| matches!(self.e.is_constant(self, None, arg.x), Ok(false)))
                {
                    return self.complex_float64(x, y, converted);
                }
                for (arg, t) in [(x, &mut a), (y, &mut b)] {
                    if arg.untyped.and_then(values::rank).is_some()
                        && (arg.untyped != Some("complex") || self.e.real_constant(self, arg.x))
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
                } else if u.interface() && u.set().methods.is_empty() {
                    // An empty interface uses the operand's default type. Its
                    // representability checks precede the type mismatch.
                    errors.extend(self.finalize_expr_type(val.x, &val.ty));
                    *text = val.ty.text();
                } else {
                    if let Some(err) = val.conversion_error(self, &typed.ty) {
                        return Err(vec![err]);
                    }
                    errors.extend(self.update_expr_type(val.x, &typed.ty));
                    *text = typed.ty.text();
                }
                if x.untyped.is_some() && x.untyped != Some("nil") {
                    *converted = Some(a.clone());
                }
                u.key()
            }
        };
        let pos = x.x.pos();
        if a != b || (x.untyped.is_none() && y.untyped.is_none() && x.ty.key() != y.ty.key()) {
            errors.push((
                pos,
                format!(
                    "invalid operation: {} (mismatched types {a} and {b})",
                    self.call_text()
                ),
            ));
            return Err(errors);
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
            errors.push((
                pos,
                format!("invalid argument: arguments have type {a}, expected floating-point"),
            ));
            return Err(errors);
        }
        Ok(errors)
    }

    pub(super) fn extremum_type(&self, name: &str, args: &[Actual<'_>]) -> usize {
        let mut selection = Extremum::default();
        for i in 0..args.len() {
            selection.include(self, name, args, i);
        }
        selection.type_index
    }

    fn extrema(&self, name: &str, args: &[Actual<'_>], selection: &mut Extremum) -> NumericResult {
        let mut errors = Vec::new();
        let mut current = &args[0];
        let mut winner = 0;
        // matchTypes promotes only the pair being compared. Each discarded
        // expression retains its last untyped kind until the final conversion.
        let mut kinds = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            if arg.ty.invalid_description() {
                return Err(errors);
            }
            let Some(class) = arg.ty.ordered() else {
                let desc = arg.operand(self);
                errors.push((
                    arg.x.pos(),
                    format!("invalid argument: {desc} cannot be ordered"),
                ));
                return Err(errors);
            };
            if i > 0
                && (Some(class) != current.ty.ordered()
                    || (current.untyped.is_none()
                        && arg.untyped.is_none()
                        && current.ty.key() != arg.ty.key()))
            {
                let source = arg.source(self);
                errors.push((
                    arg.x.pos(),
                    format!(
                        "invalid argument: mismatched types {} (previous argument) and {} (type of {source})",
                        current.type_name(),
                        arg.type_name()
                    ),
                ));
                return Err(errors);
            }
            if current.untyped.is_none() {
                if arg.untyped.is_some() {
                    if let Some(err) = arg.conversion_error(self, &current.ty) {
                        errors.push(err);
                        return Err(errors);
                    }
                    errors.extend(self.update_expr_type(arg.x, &current.ty));
                }
            } else if arg.untyped.is_none() {
                let selected = Actual {
                    untyped: current.untyped,
                    ..args[winner].clone()
                };
                if selection.runtime {
                    errors.extend(self.finalize_promoted_type(
                        selected.x,
                        &arg.ty,
                        selected.untyped,
                    ));
                } else if let Some(err) = selected.conversion_error(self, &arg.ty) {
                    errors.push(err);
                    return Err(errors);
                }
            }
            selection.include(self, name, args, i);
            current = &args[selection.type_index];
            if current.untyped.is_some() {
                kinds.push(current.untyped);
                kinds[winner] = current.untyped;
                winner = selection.winner;
            }
        }
        // A nonconstant untyped result takes its default type before the
        // remaining operands are updated in source order.
        if current.untyped.is_some() && !selection.runtime {
            return Ok(errors);
        }
        let defaulted = current.untyped.map(|_| winner);
        let rest = (0..kinds.len()).filter(|&i| i != winner);
        for i in defaulted.into_iter().chain(rest) {
            errors.extend(self.finalize_promoted_type(args[i].x, &current.ty, kinds[i]));
        }
        Ok(errors)
    }
}
