//! Assignment follows inference. A typed argument may determine T while a
//! later untyped constant must still fit the chosen type.
use super::{Actual, Diagnostic, Expr, Mode, Ty};

pub(super) fn nilable(ty: &Ty<'_>) -> bool {
    ty.signature.is_some()
        || ty.interface()
        || matches!(
            ty.x,
            Expr::Star { .. }
                | Expr::MapType { .. }
                | Expr::ChanType { .. }
                | Expr::FuncType(_)
                | Expr::Ellipsis { .. }
                | Expr::ArrayType { len: None, .. }
        )
        || matches!(ty.named(), Some((p,"Pointer")) if p.import_path=="unsafe")
}

// None means assignable. Interface mismatches include a method diagnostic.
pub(super) fn failure(actual: &Ty<'_>, want: &Ty<'_>) -> Option<String> {
    // go/types checks interface implementation after resolving aliases.
    // The enclosing assignment diagnostic still names the declared types.
    let mut a = actual.expand(true);
    if matches!(a.x, Expr::Ident(n) if n.name == "any") && a.interface() && a.local_type().is_none()
    {
        a = a.empty_interface();
    }
    let b = want.expand(true);
    if b.underlying().interface() {
        return a.mismatch(&b, "implement").map(|msg| format!(": {msg}"));
    }
    // An identical underlying pointer can be assigned if at least
    // one type is unnamed. Only a mismatch needs the interface hint.
    if a.bound().is_none()
        && let Some(detail) = b.interface_pointer_error()
    {
        return (!assignable(&a, &b))
            .then(|| format!(": {} does not implement {} ({detail})", a.text(), b.text()));
    }
    if a.underlying().interface() && a.bound().is_none() && b.mismatch(&a, "implement").is_none() {
        return Some(": need type assertion".into());
    }
    // go/types.operand.assignableTo checks every specific term when
    // the opposite operand has no name. Keep the first failing term.
    let (bound, from_param) = match (a.bound(), b.bound()) {
        (Some(t), _) if !named(&b) => (t, true),
        (_, Some(t)) if !named(&a) => (t, false),
        _ => return (!assignable(&a, &b)).then(String::new),
    };
    let Some(terms) = bound.set().terms.filter(|t| !t.is_empty()) else {
        return Some(String::new());
    };
    for term in terms {
        let t = term.ty.expand(true);
        if from_param && !assignable(&t, &b) {
            return Some(format!(
                ": cannot assign {} (in {}) to {}",
                term.ty.text(),
                a.text(),
                want.text()
            ));
        }
        if !from_param && !assignable(&a, &t) {
            return Some(format!(
                ": cannot assign {} to {} (in {})",
                actual.text(),
                term.ty.text(),
                b.text()
            ));
        }
    }
    None
}

pub(super) fn named(ty: &Ty<'_>) -> bool {
    ty.signature.is_none()
        && (matches!(ty.x, Expr::Ident(_) | Expr::Selector { .. })
            || ty.local_type().is_some()
            || ty.named().is_some())
}

fn assignable(a: &Ty<'_>, b: &Ty<'_>) -> bool {
    if a.key() == b.key() {
        return true;
    }
    if named(a) && named(b) {
        return false;
    }
    let a = a.underlying();
    let b = b.underlying();
    if let (Expr::ChanType { dir, value: x, .. }, Expr::ChanType { value: y, .. }) = (a.x, b.x) {
        use crate::go::ast::{RECV, SEND};
        if *dir == SEND | RECV && a.at(x).key() == b.at(y).key() {
            return true;
        }
    }
    a.key() == b.key()
}

pub(super) fn source(call: &Ty<'_>, x: &Expr) -> String {
    call.file.operand_text(x)
}

pub(super) fn check(
    call: &Ty<'_>,
    arg: &Actual<'_>,
    want: &Ty<'_>,
) -> Result<Vec<Diagnostic>, Diagnostic> {
    let Expr::Call { fun, .. } = call.x else {
        unreachable!("assignment requires a call")
    };
    check_value(call, arg, want, || {
        format!("argument to {}", call.file.operand_text(fun))
    })
}

pub(super) fn check_value(
    call: &Ty<'_>,
    arg: &Actual<'_>,
    want: &Ty<'_>,
    context: impl Fn() -> String,
) -> Result<Vec<Diagnostic>, Diagnostic> {
    let actual = &arg.ty;
    if actual.invalid_underlying()
        || actual.invalid_type()
        || want.invalid_type()
        || arg.untyped.is_none() && actual.key() == want.key()
    {
        return Ok(Vec::new());
    }
    let u = want.underlying();
    let error = |desc: String, target: &Ty<'_>, cause: &str| {
        (
            arg.x.pos(),
            format!(
                "cannot use {desc} as {} value in {}{cause}",
                target.text(),
                context()
            ),
        )
    };
    // An untyped operand must be representable by every specific type
    // of the parameter. A failure names the parameter, not a single term.
    if arg.untyped.is_some() && want.bound().is_some() {
        if arg.conversion_error(call, want).is_some() {
            return Err(error(arg.operand(call), want, ""));
        }
        return Ok(call.update_expr_type(arg.x, want));
    }
    if arg.untyped == Some("nil") {
        return if nilable(&u) {
            Ok(Vec::new())
        } else {
            Err(error("nil".into(), want, ""))
        };
    }

    // An untyped constant assigned to an interface first acquires its
    // default type. Check for overflow before testing the method set.
    let target = if u.interface() { actual } else { want };
    let mut value = None;
    if let Some(kind) = arg.untyped {
        let base = target.underlying();
        if let Expr::Ident(n) = base.x {
            let name = n.name.as_str();
            // go/types.representableConst permits unknown constants for any
            // basic target. The operator already reported the precision loss.
            if matches!(name, "bool" | "string" | "unsafe.Pointer")
                && call
                    .e
                    .is_constant(call, None, arg.x)
                    .is_err_and(|e| e.unknown)
            {
                return Ok(Vec::new());
            }
            if !u.interface() && name == kind && matches!(kind, "bool" | "string") {
                return Ok(Vec::new());
            }
            if super::values::rank(kind).is_some()
                && crate::getgo::render::numeric(name)
                && matches!(arg.x, Expr::BasicLit(_))
                && kind != "complex"
            {
                if let Some((text, reason)) =
                    call.e
                        .numeric_assignment_error(name, kind, call.file.text(arg.x))
                {
                    let s = arg.source(call);
                    let desc = constant(&s, &text, Some(kind), actual);
                    return Err(error(desc, target, reason));
                }
                if !u.interface() {
                    return Ok(Vec::new());
                }
            } else if super::values::rank(kind).is_some()
                && (crate::getgo::render::numeric(name)
                    || matches!(name, "complex64" | "complex128"))
            {
                if let Some((text, reason)) = call.e.argument_constant(call, arg.x, Some(name)) {
                    if let Some(reason) = reason {
                        let s = arg.source(call);
                        let desc = constant(&s, &text, Some(kind), actual);
                        return Err(error(desc, target, reason));
                    }
                    value = Some(text);
                } else {
                    let mut errors = call.update_expr_type(arg.x, target);
                    if u.interface()
                        && let Some(cause) = failure(actual, want)
                    {
                        let desc = format!(
                            "{} (value of {})",
                            arg.source(call),
                            actual.described_type()
                        );
                        errors.push(error(desc, want, &cause));
                    }
                    return Ok(errors);
                }
                if !u.interface() {
                    return Ok(Vec::new());
                }
            }
        }
    }

    let Some(cause) = failure(actual, want) else {
        return Ok(Vec::new());
    };

    let s = arg.source(call);
    let kind = if u.interface() { None } else { arg.untyped };
    let desc = if let Some(text) =
        value.or_else(|| call.e.argument_constant(call, arg.x, None).map(|p| p.0))
    {
        constant(&s, &text, kind, actual)
    } else if u.interface() && arg.untyped.is_some() {
        format!("{s} (value of {})", actual.described_type())
    } else {
        format!("{s} ({})", arg.description())
    };
    // Untyped operands that cannot convert to the target fail before
    // go/types checks interface implementation.
    Err(error(desc, want, if kind.is_some() { "" } else { &cause }))
}

impl Actual<'_> {
    pub(super) fn source(&self, site: &Ty<'_>) -> String {
        match self.mode {
            Mode::FunctionResult(i) => super::function_result(i),
            Mode::OkValue => "ok value of (comma, ok) expression".into(),
            _ => source(site, self.x),
        }
    }

    pub(super) fn description(&self) -> String {
        if let Some(kind) = self.untyped {
            return format!("untyped {kind} value");
        }
        let mode = match self.mode {
            Mode::Invalid(_) => "invalid",
            Mode::Variable => "variable",
            Mode::Value | Mode::NamedResult(_) | Mode::OkValue | Mode::FunctionResult(_) => "value",
            Mode::MapIndex => "map index expression",
            Mode::CommaOk => "comma, ok expression",
        };
        format!("{mode} of {}", self.ty.described_type())
    }
}

impl Ty<'_> {
    pub(in crate::getgo) fn described_type(&self) -> String {
        if let Some(bound) = self.bound() {
            return format!("type {} constrained by {}", self.text(), bound.text());
        }
        let ty = self;
        let kind = if ty.local_type().is_some()
            || ty
                .named()
                .is_some_and(|(pkg, _)| pkg.import_path != "unsafe")
            || matches!(ty.x, Expr::Ident(_)) && ty.interface()
        {
            let base = ty.underlying();
            let what = base.composite_kind().unwrap_or_else(|| match base.x {
                Expr::Ident(n) if n.name != "unsafe.Pointer" => &n.name,
                _ => base.named().map_or("", |(_, name)| name),
            });
            format!("{what} ")
        } else {
            String::new()
        };
        format!("{kind}type {}", ty.text())
    }
}

pub(super) fn constant(s: &str, text: &str, kind: Option<&str>, ty: &Ty<'_>) -> String {
    let desc = match kind {
        Some(k) if s == text => format!("untyped {k} constant"),
        Some(k) => format!("untyped {k} constant {text}"),
        None if s == text => format!("constant of {}", ty.described_type()),
        None => format!("constant {text} of {}", ty.described_type()),
    };
    format!("{s} ({desc})")
}
