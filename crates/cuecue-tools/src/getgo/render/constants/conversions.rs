//! Type identity and representability checks shared by Go constant operations.
use super::super::{Extractor, numeric};
use super::{
    BTreeSet, Constant, ConstantType, Expr, IBig, Scope, Writer, basic, constant_description,
};

#[derive(PartialEq)]
pub(super) enum Identity<'a> {
    Named(&'a str, &'a str),
    Local(*const super::Spec),
}

impl<'a> ConstantType<'a> {
    // Follow aliases but stop at a defined type. Two packages can declare
    // different types with the same spelling and underlying representation.
    pub(super) fn identity(self, e: &'a Extractor<'_>) -> Identity<'a> {
        let name = match self {
            Self::Builtin(name) => name,
            Self::Local(_, _, id) => return Identity::Local(id),
            Self::Declared(mut s, mut x) => {
                let mut seen = BTreeSet::new();
                while let Some((pkg, name)) = s.named(e, x) {
                    let key = (pkg.import_path.as_str(), name);
                    let Some((file, typ, true)) = pkg.decl(name) else {
                        return Identity::Named(key.0, key.1);
                    };
                    if !seen.insert(key) {
                        return Identity::Named(key.0, key.1);
                    }
                    s = Scope { pkg, file };
                    x = typ;
                }
                basic(x.unparen()).unwrap_or_else(|| s.file.text(x))
            }
        };
        Identity::Named(
            "",
            match name {
                "byte" => "uint8",
                "rune" => "int32",
                _ => name,
            },
        )
    }
}

impl Constant {
    pub(super) fn description(&self, typ: Option<ConstantType<'_>>, source: &str) -> String {
        let (kind, text) = self.diagnostic();
        constant_description(typ, kind, &text, source)
    }

    pub(super) fn diagnostic(&self) -> (&'static str, String) {
        match self {
            Self::Num(n) => (if n.float { "float" } else { "int" }, n.diagnostic()),
            Self::Complex(re, im) => (
                "complex",
                format!("({} + {}i)", re.diagnostic(), im.diagnostic()),
            ),
            Self::Bool(b) => ("bool", b.to_string()),
            Self::Str(b) => ("string", Self::string_diagnostic(b)),
        }
    }

    pub(super) fn is_zero(&self) -> bool {
        match self {
            Self::Num(n) => n.n == IBig::ZERO,
            Self::Complex(re, im) => re.n == IBig::ZERO && im.n == IBig::ZERO,
            _ => false,
        }
    }

    pub(super) fn integer(&self) -> bool {
        match self {
            Self::Num(n) => n.clone().into_integer().is_some(),
            Self::Complex(re, im) => im.n == IBig::ZERO && re.clone().into_integer().is_some(),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Conversion {
    Explicit,
    Implicit,
}

impl<'a> Writer<'a> {
    pub(super) fn convert(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        v: Constant,
        from: Option<ConstantType<'a>>,
        to: ConstantType<'a>,
        mode: Conversion,
    ) -> Option<Constant> {
        let target = to.basic(self.e)?;
        let number = matches!(v, Constant::Num(_) | Constant::Complex(..));
        let numeric_target = numeric(target) || matches!(target, "complex64" | "complex128");
        let floating = matches!(target, "float32" | "float64" | "complex64" | "complex128");
        let mut reason = "overflows";
        if number && numeric_target {
            if floating {
                if let Some(value) = v.clone().converted(Some(target)) {
                    return Some(value);
                }
            } else {
                let bits = self.e.target.basic(target)?.size? * 8;
                let signed = target.starts_with("int") || target == "rune";
                let check = match &v {
                    Constant::Num(n) => n.representable(bits, signed),
                    Constant::Complex(re, im) if im.n == IBig::ZERO => {
                        re.representable(bits, signed)
                    }
                    _ => Err("truncated to"),
                };
                match check {
                    Ok(()) => return v.converted(Some(target)),
                    Err(err) => reason = err,
                }
            }
        } else if matches!(
            (&v, target),
            (Constant::Str(_), "string") | (Constant::Bool(_), "bool")
        ) {
            return Some(v);
        }
        let source = s.file.expression(x);
        let desc = if let Some(t) = from
            && let Some(base) = t.basic(self.e)
            && base != t.name()
        {
            format!("constant {} of {base} type {}", v.diagnostic().1, t.name())
        } else {
            v.description(from, &source)
        };
        let pos = self.constant_position(s, x.pos());
        // go/types checks arithmetic results against their underlying basic type.
        let name = if mode == Conversion::Implicit {
            target
        } else {
            to.name()
        };
        self.render_error = Some(
            if mode == Conversion::Explicit
                && reason == "overflows"
                && numeric_target
                && let Constant::Num(n) = &v
                && !n.float
                && !floating
            {
                format!("{pos}: constant {} overflows {name}", n.show())
            } else if mode == Conversion::Explicit || !number || !numeric_target {
                format!("{pos}: cannot convert {source} ({desc}) to type {name}")
            } else {
                format!("{pos}: {source} ({desc}) {reason} {name}")
            },
        );
        None
    }
}
