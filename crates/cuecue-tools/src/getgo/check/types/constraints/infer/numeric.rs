//! go/types built-ins that preserve untyped constants. Use the same exact
//! constant arithmetic as the schema writer for implicit conversions.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Token, Ty, assign, values};
use crate::getgo::render::numeric;

impl Context<'_> {
    pub(in super::super) fn numeric_init(&mut self, x: &Expr, typ: Option<&Expr>, tok: Token) {
        if self.has_invalid_operand(x) {
            return;
        }
        let site = self.ty(x);
        let Some(arg) = site.single(&mut BTreeSet::new()) else {
            return;
        };
        let constant = tok == Token::Const;
        if constant {
            match self.e.is_constant(self.pkg, self.file, x) {
                Ok(true) if typ.is_some() => {}
                Ok(true) => return,
                Ok(false) => {
                    return self.error(x.pos(), format!("{} is not constant", arg.operand(&site)));
                }
                Err(msg) => return self.errors.push(msg),
            }
        }
        let target = typ.map_or_else(|| arg.ty.clone(), |t| site.at(t));
        if let Err((pos, msg)) = assign::check_value(&site, &arg, &target, || {
            if constant {
                "constant declaration".into()
            } else {
                "variable declaration".into()
            }
        }) {
            self.error(pos, msg);
        }
    }
}

impl Actual<'_> {
    fn type_name(&self) -> String {
        self.untyped
            .map_or_else(|| self.ty.text(), |k| format!("untyped {k}"))
    }

    fn implicit_error(&self, site: &Ty<'_>, target: &str) -> Option<Diagnostic> {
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
                    .argument_constant(site.pkg, site.file, self.x, Some(target))?;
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
    pub(super) fn numeric_call(&self, name: &str, args: &[Actual<'_>]) -> Vec<Diagnostic> {
        let x = &args[0];
        match name {
            "min" | "max" => self.extrema(name, args),
            "complex" => self.complex(x, &args[1]),
            _ if x.untyped == Some("nil") => {
                vec![(x.x.pos(), "cannot convert nil to type complex128".into())]
            }
            _ if x.untyped.and_then(values::rank).is_some()
                || matches!(x.ty.underlying().key().as_str(), "complex64" | "complex128") =>
            {
                Vec::new()
            }
            _ => vec![(
                x.x.pos(),
                format!(
                    "invalid argument: argument has type {}, expected complex type",
                    x.type_name()
                ),
            )],
        }
    }

    fn complex(&self, x: &Actual<'_>, y: &Actual<'_>) -> Vec<Diagnostic> {
        let mut a = x.type_name();
        let mut b = y.type_name();
        let base = match (x.untyped, y.untyped) {
            (Some(k), Some(l)) => {
                if k == "nil" || l == "nil" {
                    return [x, y]
                        .into_iter()
                        .filter_map(|arg| arg.implicit_error(self, "float64"))
                        .collect();
                }
                for (arg, t) in [(x, &mut a), (y, &mut b)] {
                    if arg.untyped.and_then(values::rank).is_some()
                        && (arg.untyped != Some("complex")
                            || self.e.real_constant(self.pkg, self.file, arg.x))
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
                        return vec![err];
                    }
                    *text = typed.ty.text();
                }
                u.key()
            }
        };
        let pos = x.x.pos();
        if a != b {
            return vec![(
                pos,
                format!(
                    "invalid operation: {} (mismatched types {a} and {b})",
                    self.call_text()
                ),
            )];
        }
        if !matches!(base.as_str(), "float32" | "float64" | "untyped float") {
            return vec![(
                pos,
                format!("invalid argument: arguments have type {a}, expected floating-point"),
            )];
        }
        Vec::new()
    }

    fn extrema(&self, name: &str, args: &[Actual<'_>]) -> Vec<Diagnostic> {
        let mut current = &args[0];
        let mut winner = 0;
        let mut converted = 0;
        let tuple =
            matches!(self.x, Expr::Call { args: xs, .. } if xs.len() == 1 && args.len() > 1);
        for (i, arg) in args.iter().enumerate() {
            let base = arg.ty.underlying().text();
            let result = || match i {
                0 => "1st".into(),
                1 => "2nd".into(),
                2 => "3rd".into(),
                _ => format!("{}th", i + 1),
            };
            if base != "string" && !numeric(&base) {
                let desc = if tuple {
                    format!("{} function result ({})", result(), arg.description())
                } else {
                    arg.operand(self)
                };
                return vec![(
                    arg.x.pos(),
                    format!("invalid argument: {desc} cannot be ordered"),
                )];
            }
            if i == 0 {
                continue;
            }
            if (base == "string") != (current.ty.underlying().text() == "string")
                || (current.untyped.is_none()
                    && arg.untyped.is_none()
                    && current.ty.key() != arg.ty.key())
            {
                let source = if tuple {
                    format!("{} function result", result())
                } else {
                    self.file.expression(arg.x)
                };
                return vec![(
                    arg.x.pos(),
                    format!(
                        "invalid argument: mismatched types {} (previous argument) and {} (type of {source})",
                        current.type_name(),
                        arg.type_name()
                    ),
                )];
            }
            if current.untyped.is_none() {
                if let Some(err) = arg.implicit_error(self, &current.ty.underlying().text()) {
                    return vec![err];
                }
            } else if arg.untyped.is_none() {
                let selected = Actual {
                    untyped: current.untyped,
                    ..args[winner].clone()
                };
                if let Some(err) = selected.implicit_error(self, &base) {
                    return vec![err];
                }
                converted = i;
                current = arg;
            } else {
                if arg.untyped.and_then(values::rank) > current.untyped.and_then(values::rank) {
                    current = arg;
                }
                if self
                    .e
                    .preferred_constant(self.pkg, self.file, name, args[winner].x, arg.x)
                {
                    winner = i;
                }
            }
        }
        // go/types updates the other untyped arguments only after all
        // comparisons succeed, including operands that did not win.
        args[..converted]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != winner)
            .filter_map(|(_, a)| a.implicit_error(self, &current.ty.underlying().text()))
            .collect()
    }
}
