//! Assignment follows inference. A typed argument may determine T while a
//! later untyped constant must still fit the chosen type.
use super::{Actual, Diagnostic, Expr, Ty};

pub(super) fn nilable(ty: &Ty<'_>) -> bool {
    ty.interface()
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
    if want.underlying().interface() {
        return actual
            .mismatch(want, "implement")
            .map(|msg| format!(": {msg}"));
    }
    if actual.underlying().interface()
        && actual.bound().is_none()
        && want.mismatch(actual, "implement").is_none()
    {
        return Some(": need type assertion".into());
    }
    (actual.key() != want.key() && !assignable(actual, want)).then(String::new)
}

fn assignable(actual: &Ty<'_>, want: &Ty<'_>) -> bool {
    let a = actual.expand(true);
    let b = want.expand(true);
    // Identical underlying types suffice when at least one type is unnamed.
    // Predeclared basic types, like defined types, count as named.
    let named = |ty: &Ty<'_>| {
        ty.signature.is_none()
            && (matches!(ty.x, Expr::Ident(_) | Expr::Selector { .. }) || ty.named().is_some())
    };
    if named(&a) && named(&b) {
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
    if let Expr::Call { fun, .. } = x
        && call.pkg.builtin(fun).is_some_and(super::numeric_builtin)
    {
        return call.at(x).call_text();
    }
    if let Expr::CompositeLit { typ: Some(t), .. } = x {
        return format!("{}{{}}", call.file.expression(t));
    }
    if let Expr::FuncLit { typ, .. } = x {
        return format!(
            "({} literal)",
            call.file.expression(&Expr::FuncType(typ.clone()))
        );
    }
    call.file.expression(x)
}

pub(super) fn check(call: &Ty<'_>, arg: &Actual<'_>, want: &Ty<'_>) -> Result<(), Diagnostic> {
    let Expr::Call { fun, .. } = call.x else {
        unreachable!("assignment requires a call")
    };
    check_value(call, arg, want, || {
        let name = match call.pkg.builtin(fun) {
            Some(name @ ("print" | "println")) => format!("built-in {name}"),
            _ => call.at(fun).text(),
        };
        format!("argument to {name}")
    })
}

pub(super) fn check_value(
    call: &Ty<'_>,
    arg: &Actual<'_>,
    want: &Ty<'_>,
    context: impl Fn() -> String,
) -> Result<(), Diagnostic> {
    let actual = &arg.ty;
    if arg.untyped.is_none() && actual.key() == want.key() {
        return Ok(());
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
    if arg.untyped == Some("nil") {
        return if nilable(&u) {
            Ok(())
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
            if !u.interface() && name == kind && matches!(kind, "bool" | "string") {
                return Ok(());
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
                    let s = source(call, arg.x);
                    let desc = constant(&s, &text, Some(kind), actual);
                    return Err(error(desc, target, reason));
                }
                if !u.interface() {
                    return Ok(());
                }
            } else if super::values::rank(kind).is_some()
                && (crate::getgo::render::numeric(name)
                    || matches!(name, "complex64" | "complex128"))
            {
                if let Some((text, reason)) =
                    call.e
                        .argument_constant(call.pkg, call.file, arg.x, Some(name))
                {
                    if let Some(reason) = reason {
                        let s = source(call, arg.x);
                        let desc = constant(&s, &text, Some(kind), actual);
                        return Err(error(desc, target, reason));
                    }
                    value = Some(text);
                }
                if !u.interface() {
                    return Ok(());
                }
            }
        }
    }

    let Some(cause) = failure(actual, want) else {
        return Ok(());
    };

    let s = source(call, arg.x);
    let kind = if u.interface() { None } else { arg.untyped };
    let desc = if let Some(text) = value.or_else(|| {
        call.e
            .argument_constant(call.pkg, call.file, arg.x, None)
            .map(|p| p.0)
    }) {
        constant(&s, &text, kind, actual)
    } else {
        format!("{s} ({})", arg.description())
    };
    Err(error(desc, want, &cause))
}

impl Actual<'_> {
    pub(super) fn description(&self) -> String {
        let mode = if self.addressable {
            "variable"
        } else {
            "value"
        };
        format!("{mode} of {}", self.ty.described_type())
    }
}

impl Ty<'_> {
    fn described_type(&self) -> String {
        let ty = self;
        let kind = if ty.named().is_some() || matches!(ty.x, Expr::Ident(_)) && ty.interface() {
            let base = ty.underlying();
            let what = match base.x {
                Expr::ArrayType { len: None, .. } => "slice",
                Expr::ArrayType { .. } => "array",
                Expr::StructType { .. } => "struct",
                Expr::Star { .. } => "pointer",
                Expr::FuncType(_) => "func",
                Expr::MapType { .. } => "map",
                Expr::ChanType { .. } => "chan",
                _ if base.interface() => "interface",
                Expr::Ident(n) => &n.name,
                _ => "",
            };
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
