//! A selector on a type produces a method expression. A selector on a
//! value binds its receiver and may take the address of a variable.
use super::super::{Extractor, File, Package, Spec, application};
use super::{Actual, BTreeSet, Diagnostic, Expr, Mode, Selection, Ty, methods};
use crate::getgo::exported;

impl<'a> Ty<'a> {
    pub(super) fn receiver(&self, seen: &mut BTreeSet<*const Expr>) -> Option<(Actual<'a>, bool)> {
        if super::super::super::is_type(self.e, self.pkg, self.file, &self.bounds, self.x) {
            // The type checker reports invalid instantiations before
            // selection. They have no signature to check at the call site.
            let mut ty = self.clone();
            while let Expr::Star { x, .. } = ty.x {
                ty = ty.at(x);
            }
            if matches!(application(ty.x).0, Expr::Paren { .. }) {
                return None;
            }
            if let Some((pkg, name)) = ty.named()
                && let Some((_, Spec::Type { type_params, .. })) = pkg.type_spec(name)
                && application(ty.x).1.len()
                    != type_params.as_ref().map_or(0, super::FieldList::num_fields)
            {
                return None;
            }
            Some((
                Actual {
                    x: self.x,
                    ty: self.clone(),
                    untyped: None,
                    mode: Mode::Value,
                },
                true,
            ))
        } else {
            Some((self.single(seen)?, false))
        }
    }
}

impl<'a> Actual<'a> {
    pub(super) fn select(&self, name: &str, pkg: &str) -> Option<Selection<'a>> {
        methods::select(&self.ty, self.mode == Mode::Variable, |n, path| {
            name == n && (exported(n) || path == pkg)
        })
    }

    fn missing(&self, name: &str, pkg: &str) -> String {
        let typ = self
            .untyped
            .map_or_else(|| self.ty.text(), |k| format!("untyped {k}"));
        let base = self.ty.expand(true);
        if let Expr::Star { x, .. } = base.x
            && base.at(x).underlying().interface()
        {
            return format!("type {typ} is pointer to interface, not interface");
        }
        lookup_error(
            &self.ty,
            self.mode == Mode::Variable,
            name,
            pkg,
            &typ,
            false,
        )
    }
}

pub(super) fn lookup_error(
    ty: &Ty<'_>,
    addressable: bool,
    name: &str,
    pkg: &str,
    typ: &str,
    literal: bool,
) -> String {
    fn tail(name: &str) -> &str {
        name.char_indices().nth(1).map_or(name, |(i, _)| &name[i..])
    }
    let missing = if literal {
        format!("unknown field {name} in struct literal of type {typ}")
    } else {
        format!("type {typ} has no field or method {name}")
    };
    let similar = methods::select(ty, addressable, |n, _| {
        n != "_" && cuecue_stdlib::text::equal_fold(n, name)
    });
    let (kind, alt, path) = match similar {
        Some(Selection::Method(m)) => ("method", m.name, m.owner.pkg.import_path.as_str()),
        Some(Selection::Field(field, _, _)) => (
            "field",
            field.ids.last().expect("selected field").name.as_str(),
            field.package,
        ),
        _ => return missing,
    };
    let same_tail = tail(name) == tail(alt);
    let label = if literal {
        alt.to_owned()
    } else {
        format!("{kind} {alt}")
    };
    if pkg == path || exported(alt) && (exported(name) || same_tail) {
        format!("{missing}, but does have {label}")
    } else if exported(name) && same_tail {
        format!("{missing}, but does have unexported {label}")
    } else if name == alt && literal {
        format!("cannot refer to unexported field {alt} in struct literal of type {typ}")
    } else if name == alt {
        format!("cannot refer to unexported {kind} {alt}")
    } else {
        missing
    }
}

pub(in crate::getgo::check) fn selector_error(
    e: &Extractor,
    pkg: &Package,
    file: &File,
    expr: &Expr,
    invalid: &BTreeSet<*const Expr>,
) -> Option<Diagnostic> {
    let Expr::Selector { x, sel } = expr else {
        return None;
    };
    let base = Ty::new(e, pkg, file, x, Some(invalid));
    let (arg, type_expr) = base.receiver(&mut BTreeSet::new())?;
    if arg.ty.invalid_type() {
        return None;
    }
    let name = &sel.name;
    let message = match arg.select(name, &pkg.import_path) {
        Some(Selection::Pointer) if type_expr => {
            let typ = arg.ty.text();
            format!(
                "invalid method expression {typ}.{name} (needs pointer receiver (*{typ}).{name})"
            )
        }
        Some(Selection::Pointer) => {
            format!("cannot call pointer method {name} on {}", arg.ty.text())
        }
        Some(Selection::Ambiguous) => format!("ambiguous selector {}.{name}", file.expression(x)),
        Some(Selection::Field(..)) if type_expr => {
            return Some((
                x.pos(),
                format!(
                    "operand for field selector {name} must be value of type {}",
                    arg.ty.text()
                ),
            ));
        }
        Some(_) if name != "_" => return None,
        _ => format!(
            "{}.{name} undefined ({})",
            file.expression(x),
            arg.missing(name, &pkg.import_path)
        ),
    };
    Some((sel.pos(), message))
}
